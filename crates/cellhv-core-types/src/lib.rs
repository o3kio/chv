//! Platform-neutral domain model for the CellHV Core authority.
//!
//! These types intentionally contain no control-plane, cloud-platform, provider,
//! protocol, or Cloud Hypervisor implementation details.

pub use chv_common::migration_tuning::{
    MigrationSendOptions, MigrationTimeoutStrategy, MigrationTuningError,
    DEFAULT_MIGRATION_CONNECTIONS, DEFAULT_MIGRATION_DOWNTIME_MS, DEFAULT_MIGRATION_TIMEOUT_S,
    MAX_MIGRATION_CONNECTIONS, MIN_MIGRATION_CONNECTIONS, MIN_MIGRATION_DOWNTIME_MS,
    MIN_MIGRATION_TIMEOUT_S,
};
pub use chv_common::platform::{
    generate_platform_uuid, validate_platform_identity_transition, PlatformIdentity,
};
pub use chv_common::restore_options::{
    MemoryRestoreMode, ResolvedRestoreOptions, RestoreOptions, RestoreOptionsError,
};
pub use chv_errors::ChvError;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;

mod boot;
pub use boot::{
    is_valid_sha256_digest, validate_boot_cmdline, validate_boot_kernel_release,
    validate_sha256_digest, BootArtifactMediaType, BootArtifactRef, BootArtifactSetManifest,
    BootArtifactSetRef, BootSpec, VmBootSpecV1, MAX_BOOT_CMDLINE_BYTES, MAX_KERNEL_RELEASE_BYTES,
};
pub use chv_common::balloon::BalloonConfig;
pub use chv_common::hypervisor::{validate_hugepage_policy, validate_hugepage_size_bytes};
pub use chv_common::hypervisor::{
    CoreScheduling, CpuTopology, PerformanceProfile, ResolvedCpuPlacement,
    HUGEPAGE_SIZE_1GIB_BYTES, HUGEPAGE_SIZE_2MIB_BYTES, MAX_SUPPORTED_VCPUS,
    SUPPORTED_HUGEPAGE_SIZES_BYTES,
};
pub use chv_common::BootMode;

/// Map the shared placement-resolution error into the structured Core error
/// taxonomy. Invalid combinations/values are `InvalidArgument`; named profiles
/// whose slice-2+ capabilities are not implemented are `Unimplemented`.
pub fn resolve_cpu_placement(
    vcpus: u32,
    profile: Option<PerformanceProfile>,
    topology: Option<CpuTopology>,
    core_scheduling: Option<CoreScheduling>,
) -> Result<ResolvedCpuPlacement, ChvError> {
    chv_common::hypervisor::resolve_cpu_placement(vcpus, profile, topology, core_scheduling)
        .map_err(|error| match error {
            chv_common::hypervisor::CpuPlacementError::Invalid { field, reason } => {
                ChvError::InvalidArgument {
                    field: field.to_string(),
                    reason,
                }
            }
            chv_common::hypervisor::CpuPlacementError::Unsupported { reason, .. } => {
                ChvError::Unimplemented { reason }
            }
        })
}

/// Validate the vCPU count bound against the shared pinned Cloud Hypervisor
/// limit, returning a Core `InvalidArgument` error on failure.
pub fn validate_vcpu_count(vcpus: u32) -> Result<(), ChvError> {
    chv_common::hypervisor::validate_vcpu_count(vcpus).map_err(|reason| ChvError::InvalidArgument {
        field: "compute.vcpus".to_string(),
        reason,
    })
}

/// Deterministically normalizes a JSON value for durable request identity.
pub fn canonical_json(value: &serde_json::Value) -> Result<String, serde_json::Error> {
    fn normalize(value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(map) => serde_json::Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), normalize(value)))
                    .collect(),
            ),
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(normalize).collect())
            }
            other => other.clone(),
        }
    }
    serde_json::to_string(&normalize(value))
}

/// SHA-256 identity of the canonical JSON representation.
pub fn canonical_request_fingerprint(
    value: &serde_json::Value,
) -> Result<String, serde_json::Error> {
    Ok(hex::encode(Sha256::digest(canonical_json(value)?)))
}

pub(crate) fn require_non_empty(field: &str, value: &str) -> Result<(), ChvError> {
    if value.trim().is_empty() {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: "must not be empty".to_string(),
        });
    }
    Ok(())
}

/// Rejects resource ids that could escape the runtime's path derivations.
///
/// Path-safe ids keep the runtime's `{runtime_dir}/vms/<id>` and
/// `{vm_dir}/<id>.img` derives inside the intended tree.
/// Validate and canonicalize a MAC address at the Core type boundary.
///
/// The strict canonical shape is exactly six colon-separated two-digit
/// hexadecimal octets (`02:00:00:00:00:01`). Whitespace, control characters,
/// extra or missing segments, and non-hex digits are rejected. Uppercase hex
/// is accepted and normalized to lowercase; callers persisting the result
/// store the canonical lowercase form. The input is NEVER trimmed: a value
/// carrying surrounding whitespace is invalid.
pub fn canonical_mac_address(value: &str, field: &str) -> Result<String, ChvError> {
    chv_common::canonical_mac_address(value).map_err(|reason| ChvError::InvalidArgument {
        field: field.to_string(),
        reason,
    })
}

/// Require `value` to already be the canonical lowercase MAC form.
pub fn require_canonical_mac_address(value: &str, field: &str) -> Result<(), ChvError> {
    let canonical = canonical_mac_address(value, field)?;
    if canonical != value {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason:
                "must use lowercase canonical colon-separated hex octets such as 02:00:00:00:00:01"
                    .to_string(),
        });
    }
    Ok(())
}

pub fn require_safe_id(value: &str, field: &str) -> Result<(), ChvError> {
    chv_common::validate_safe_id(value).map_err(|reason| ChvError::InvalidArgument {
        field: field.to_string(),
        reason: format!(
            "must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', ':', '/', or '\\'): {reason}"
        ),
    })
}

/// Require a network attachment or network id that is safe AND unambiguous
/// inside the `<attachment_id>::<network_ref>` persisted port identity.
///
/// Colons are rejected (not only `::`) so no legitimate id can reproduce the
/// separator; runtime matching additionally decodes only colon-free ids and
/// fails closed on ambiguous legacy values.
pub fn require_safe_network_attachment_id(value: &str, field: &str) -> Result<(), ChvError> {
    if value.contains(':') {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: "must not contain ':' because network attachment ids are encoded as <attachment_id>::<network_ref>".to_string(),
        });
    }
    require_safe_id(value, field)
}

pub const MAX_VM_DISPLAY_NAME_CHARS: usize = 64;
pub const MAX_VM_DESCRIPTION_CHARS: usize = 1024;
pub const MAX_VM_LABELS: usize = 32;
pub const MAX_VM_LABEL_KEY_CHARS: usize = 64;
pub const MAX_VM_LABEL_VALUE_CHARS: usize = 256;

/// Validate an optional operator-visible VM display name. Mirrors the BFF
/// create-name charset (ASCII alnum, space, dot, underscore, hyphen).
pub fn validate_vm_display_name(value: &str) -> Result<(), ChvError> {
    if value.is_empty() || value.chars().count() > MAX_VM_DISPLAY_NAME_CHARS {
        return Err(ChvError::InvalidArgument {
            field: "vm.display_name".to_string(),
            reason: format!("must be 1..={MAX_VM_DISPLAY_NAME_CHARS} characters"),
        });
    }
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b'.' | b'_' | b'-'))
    {
        return Err(ChvError::InvalidArgument {
            field: "vm.display_name".to_string(),
            reason: "must match ^[A-Za-z0-9 ._-]+$".to_string(),
        });
    }
    Ok(())
}

/// Validate an optional VM description: bounded printable text (no control
/// characters, including newlines).
pub fn validate_vm_description(value: &str) -> Result<(), ChvError> {
    if value.chars().count() > MAX_VM_DESCRIPTION_CHARS {
        return Err(ChvError::InvalidArgument {
            field: "vm.description".to_string(),
            reason: format!("must be at most {MAX_VM_DESCRIPTION_CHARS} characters"),
        });
    }
    if value.chars().any(char::is_control) {
        return Err(ChvError::InvalidArgument {
            field: "vm.description".to_string(),
            reason: "must not contain control characters".to_string(),
        });
    }
    Ok(())
}

/// Validate the bounded, path-safe VM label map.
pub fn validate_vm_labels(labels: &BTreeMap<String, String>) -> Result<(), ChvError> {
    if labels.len() > MAX_VM_LABELS {
        return Err(ChvError::InvalidArgument {
            field: "vm.labels".to_string(),
            reason: format!("must contain at most {MAX_VM_LABELS} labels"),
        });
    }
    for (key, value) in labels {
        let key_chars = key.chars().count();
        if key_chars == 0 || key_chars > MAX_VM_LABEL_KEY_CHARS {
            return Err(ChvError::InvalidArgument {
                field: "vm.labels".to_string(),
                reason: format!("label key must be 1..={MAX_VM_LABEL_KEY_CHARS} characters"),
            });
        }
        let mut key_bytes = key.bytes();
        let first_ok = key_bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric());
        if !first_ok
            || !key.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/')
            })
        {
            return Err(ChvError::InvalidArgument {
                field: "vm.labels".to_string(),
                reason: format!("label key {key:?} must match ^[A-Za-z0-9][A-Za-z0-9._/-]*$"),
            });
        }
        if value.chars().count() > MAX_VM_LABEL_VALUE_CHARS
            || value.chars().any(char::is_control)
            || !value.is_ascii()
        {
            return Err(ChvError::InvalidArgument {
                field: "vm.labels".to_string(),
                reason: format!(
                    "label value for {key:?} must be at most {MAX_VM_LABEL_VALUE_CHARS} printable ASCII characters"
                ),
            });
        }
    }
    Ok(())
}

macro_rules! identifier {
    ($name:ident, $field:literal) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, ChvError> {
                let value = value.into();
                if value.trim().is_empty() {
                    return Err(ChvError::InvalidArgument {
                        field: $field.to_string(),
                        reason: "must not be empty".to_string(),
                    });
                }
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl TryFrom<String> for $name {
            type Error = ChvError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let value = String::deserialize(deserializer)?;
                Self::new(value).map_err(serde::de::Error::custom)
            }
        }
    };
}

identifier!(HostId, "host_id");
identifier!(VmId, "vm_id");
identifier!(VolumeId, "volume_id");
identifier!(OperationId, "operation_id");
identifier!(EventId, "event_id");
identifier!(IdempotencyKey, "idempotency_key");
identifier!(MigrationId, "migration_id");

/// Node-local role of a Core migration operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationRole {
    Source,
    Destination,
}

impl MigrationRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Destination => "destination",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ChvError> {
        match value {
            "source" => Ok(Self::Source),
            "destination" => Ok(Self::Destination),
            other => Err(ChvError::InvalidArgument {
                field: "migration.role".to_string(),
                reason: format!("unknown migration role {other}"),
            }),
        }
    }
}

impl fmt::Display for MigrationRole {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The only Core-managed live migration mode in the P7-3 substrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationMode {
    SharedStorageMemory,
}

impl MigrationMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SharedStorageMemory => "shared_storage_memory",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ChvError> {
        match value {
            "shared_storage_memory" => Ok(Self::SharedStorageMemory),
            other => Err(ChvError::InvalidArgument {
                field: "migration.mode".to_string(),
                reason: format!("unknown or unsupported migration mode {other}"),
            }),
        }
    }
}

/// Durable node-local migration phase. This is migration-specific progress
/// state, not a second operation journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationPhase {
    Accepted,
    Prepared,
    Transferring,
    CutoverObserved,
    Activated,
    Completed,
    Refused,
    RolledBack,
    CleanupPending,
    NeedsAttention,
}

impl MigrationPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Prepared => "prepared",
            Self::Transferring => "transferring",
            Self::CutoverObserved => "cutover_observed",
            Self::Activated => "activated",
            Self::Completed => "completed",
            Self::Refused => "refused",
            Self::RolledBack => "rolled_back",
            Self::CleanupPending => "cleanup_pending",
            Self::NeedsAttention => "needs_attention",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ChvError> {
        match value {
            "accepted" => Ok(Self::Accepted),
            "prepared" => Ok(Self::Prepared),
            "transferring" => Ok(Self::Transferring),
            "cutover_observed" => Ok(Self::CutoverObserved),
            "activated" => Ok(Self::Activated),
            "completed" => Ok(Self::Completed),
            "refused" => Ok(Self::Refused),
            "rolled_back" => Ok(Self::RolledBack),
            "cleanup_pending" => Ok(Self::CleanupPending),
            "needs_attention" => Ok(Self::NeedsAttention),
            other => Err(ChvError::InvalidArgument {
                field: "migration.phase".to_string(),
                reason: format!("unknown migration phase {other}"),
            }),
        }
    }
}

/// Restart classification derived exclusively from durable migration markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationRestartClass {
    /// Source never committed the send-invoked marker.
    PreSend,
    /// Source committed the send-invoked marker without cutover proof.
    SendInvokedAmbiguous,
    /// Source observed cutover proof.
    PostCutover,
    /// Destination was claimed but receive/cutover completion is not proven.
    PreCutover,
    /// Destination observed receive/cutover completion.
    PostCutoverObserved,
}

/// One shared migration-definition validator used by both Core acceptance and
/// the runtime. Every shared-storage memory migration definition must be raw,
/// NFS, migratable, writable, O_DIRECT, carry one exact canonical export
/// identity, share memory/hugepages, and use migratable access-mode L2
/// networks. Refusals preserve the normative contract codes.
pub fn validate_migration_definition(
    definition: &VmDefinition,
    default_backend_class: &str,
) -> Result<(), ChvError> {
    fn precondition(code: &str, reason: impl Into<String>) -> ChvError {
        ChvError::Precondition {
            code: code.to_string(),
            reason: reason.into(),
        }
    }
    fn declared_image_type(value: Option<&str>) -> Result<Option<&'static str>, ChvError> {
        value
            .map(|declared| match declared.to_ascii_lowercase().as_str() {
                "raw" => Ok("raw"),
                "qcow2" => Ok("qcow2"),
                other => Err(ChvError::InvalidArgument {
                    field: "storage.image_type".to_string(),
                    reason: format!("must be raw or qcow2, got '{other}'"),
                }),
            })
            .transpose()
    }
    fn validate_nfs_identity(mount_path: &str, fsid: &str, image_type: &str) -> Result<(), String> {
        if mount_path.trim().is_empty() {
            return Err("nfs.mount_path must not be empty".to_string());
        }
        if !std::path::Path::new(mount_path).is_absolute() {
            return Err(format!(
                "nfs.mount_path must be an absolute path, got '{mount_path}'"
            ));
        }
        if fsid.trim().is_empty() {
            return Err("nfs.fsid must not be empty".to_string());
        }
        match image_type {
            "raw" | "qcow2" => Ok(()),
            other => Err(format!(
                "nfs.image_type must be raw or qcow2, got '{other}'"
            )),
        }
    }
    fn normalize_absolute_path(value: &str) -> Option<std::path::PathBuf> {
        if value.is_empty()
            || value != value.trim()
            || value.contains('\0')
            || value.contains('\\')
            || !std::path::Path::new(value).is_absolute()
        {
            return None;
        }
        let mut normalized = std::path::PathBuf::from("/");
        for component in std::path::Path::new(value).components() {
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
    fn resolve_existing_prefix(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
        let mut resolved = std::path::PathBuf::new();
        let mut missing_tail = false;
        for component in path.components() {
            match component {
                std::path::Component::RootDir => resolved.push(std::path::Path::new("/")),
                std::path::Component::CurDir | std::path::Component::ParentDir => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "migration path must be normalized",
                    ));
                }
                std::path::Component::Prefix(_) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "migration path prefix is unsupported",
                    ));
                }
                std::path::Component::Normal(part) => {
                    resolved.push(part);
                    if missing_tail {
                        continue;
                    }
                    match std::fs::symlink_metadata(&resolved) {
                        Ok(metadata) => {
                            if metadata.file_type().is_symlink() {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidInput,
                                    format!(
                                        "migration path component {} is a symlink",
                                        resolved.display()
                                    ),
                                ));
                            }
                            resolved = std::fs::canonicalize(&resolved)?;
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            missing_tail = true;
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        Ok(resolved)
    }
    if !chv_common::is_safe_id(definition.id.as_str()) {
        return Err(ChvError::InvalidArgument {
            field: "vm_id".to_string(),
            reason: "unsafe VM id".to_string(),
        });
    }
    // ADR-055 slice 1: the control plane has no durable column/carrier for
    // `compute.topology` or `compute.core_scheduling`, and no database
    // migration is part of this slice. Refuse migration explicitly instead
    // of letting the destination rebuild a definition that silently drops
    // the requested placement.
    if definition.compute.topology.is_some() || definition.compute.core_scheduling.is_some() {
        return Err(precondition(
            "MIGRATION_UNSUPPORTED_CPU_PLACEMENT",
            format!(
                "vm {} carries compute.topology/compute.core_scheduling, which has no durable control-plane carrier for live migration in slice 1; create or update without explicit CPU placement to migrate",
                definition.id.as_str()
            ),
        ));
    }
    // #1204 B4.1: reservation-bearing VMs are refused for cross-host migration
    // at every admission/runtime preflight boundary. Never strip or downgrade
    // the reservation during destination staging.
    if definition.compute.has_reservation() {
        return Err(precondition(
            COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED,
            format!(
                "vm {} carries create-time compute reservation fields; cross-host migration is refused in B4.1",
                definition.id.as_str()
            ),
        ));
    }
    for storage in &definition.storage {
        if !chv_common::is_safe_id(storage.storage_ref.as_str()) {
            return Err(ChvError::InvalidArgument {
                field: "storage.storage_ref".to_string(),
                reason: "unsafe storage id".to_string(),
            });
        }
        if let Some(qos) = storage.qos {
            qos.validate().map_err(|reason| ChvError::InvalidArgument {
                field: "storage.qos".to_string(),
                reason: format!("volume {}: {reason}", storage.storage_ref),
            })?;
        }
        let backend_class = storage
            .backend_class
            .as_deref()
            .unwrap_or(default_backend_class);
        if backend_class != "nfs" || storage.migratable != Some(true) {
            return Err(precondition(
                "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
                format!(
                    "volume {} must be migratable nfs shared storage for live migration",
                    storage.storage_ref
                ),
            ));
        }
        match declared_image_type(storage.image_type.as_deref()) {
            Ok(Some("raw")) => {}
            Ok(Some("qcow2")) => {
                return Err(precondition(
                    "MIGRATION_UNSUPPORTED_QCOW2",
                    format!(
                        "volume {} is qcow2; shared-storage live migration requires raw",
                        storage.storage_ref
                    ),
                ));
            }
            Ok(None) | Ok(Some(_)) => {
                return Err(precondition(
                    "MIGRATION_UNSUPPORTED_QCOW2",
                    format!(
                        "volume {} has no declared raw image type for live migration",
                        storage.storage_ref
                    ),
                ));
            }
            Err(_) => {
                return Err(precondition(
                    "MIGRATION_UNSUPPORTED_QCOW2",
                    format!(
                        "volume {} has an unsupported image type for live migration",
                        storage.storage_ref
                    ),
                ));
            }
        }
        if storage.read_only {
            return Err(precondition(
                "MIGRATION_VOLUME_READ_ONLY",
                format!(
                    "volume {} is read_only; v1 has no shared read-only nfs mode",
                    storage.storage_ref
                ),
            ));
        }
        if storage.direct != Some(true) {
            return Err(precondition(
                "MIGRATION_DISK_BUFFERED_IO",
                format!(
                    "volume {} is buffered; shared-storage live migration requires O_DIRECT direct=true",
                    storage.storage_ref
                ),
            ));
        }
        let Some(nfs_mount_path_raw) = storage
            .nfs_mount_path
            .as_deref()
            .filter(|path| !path.trim().is_empty())
        else {
            return Err(precondition(
                "MIGRATION_DEST_PATH_MISMATCH",
                format!(
                    "volume {} carries no nfs_mount_path; live migration cannot prove identical absolute paths and export identity on both hosts",
                    storage.storage_ref
                ),
            ));
        };
        let Some(nfs_mount_path) = normalize_absolute_path(nfs_mount_path_raw) else {
            return Err(precondition(
                "MIGRATION_DEST_PATH_MISMATCH",
                format!(
                    "volume {} has a non-normalized or padded nfs_mount_path {nfs_mount_path_raw:?}; live migration requires an identical canonical absolute export path on both hosts",
                    storage.storage_ref
                ),
            ));
        };
        let Some(nfs_fsid) = storage
            .nfs_fsid
            .as_deref()
            .filter(|fsid| !fsid.trim().is_empty())
        else {
            return Err(precondition(
                "MIGRATION_DEST_PATH_MISMATCH",
                format!(
                    "volume {} carries no nfs_fsid; live migration cannot prove identical absolute paths and export identity on both hosts",
                    storage.storage_ref
                ),
            ));
        };
        if nfs_fsid != nfs_fsid.trim() {
            return Err(precondition(
                "MIGRATION_DEST_PATH_MISMATCH",
                format!(
                    "volume {} has a padded nfs_fsid {nfs_fsid:?}; live migration requires the exact shared export identity",
                    storage.storage_ref
                ),
            ));
        }
        if let Err(reason) = validate_nfs_identity(nfs_mount_path_raw, nfs_fsid, "raw") {
            return Err(precondition(
                "MIGRATION_DEST_PATH_MISMATCH",
                format!(
                    "volume {} has an invalid nfs export identity: {reason}",
                    storage.storage_ref
                ),
            ));
        }
        if let Some(seed_from_raw) = storage
            .seed_from
            .as_deref()
            .filter(|seed| !seed.trim().is_empty())
        {
            let seed_local = |detail: String| {
                precondition(
                    "MIGRATION_SEED_LOCAL",
                    format!(
                        "volume {} seed_from {seed_from_raw:?} is not a proven file on the shared nfs export {nfs_mount_path_raw:?}: {detail}",
                        storage.storage_ref
                    ),
                )
            };
            if seed_from_raw != seed_from_raw.trim() {
                return Err(seed_local(
                    "padded path spelling is not accepted".to_string(),
                ));
            }
            let Some(seed_path) = normalize_absolute_path(seed_from_raw) else {
                return Err(seed_local(
                    "path must be absolute and normalized (no . / .. / repeated or trailing separators)"
                        .to_string(),
                ));
            };
            if seed_path == nfs_mount_path || !seed_path.starts_with(&nfs_mount_path) {
                return Err(seed_local(
                    "path is outside the declared nfs export".to_string(),
                ));
            }
            let resolved_mount = resolve_existing_prefix(&nfs_mount_path).map_err(|error| {
                seed_local(format!("nfs export path could not be resolved: {error}"))
            })?;
            let resolved_seed = resolve_existing_prefix(&seed_path)
                .map_err(|error| seed_local(format!("seed path could not be resolved: {error}")))?;
            if resolved_seed == resolved_mount || !resolved_seed.starts_with(&resolved_mount) {
                return Err(seed_local(
                    "path or one of its symlink components escapes the nfs export".to_string(),
                ));
            }
            let seed_metadata = std::fs::symlink_metadata(&resolved_seed).map_err(|error| {
                seed_local(format!(
                    "seed path must exist as a regular file on the shared nfs export: {error}"
                ))
            })?;
            if seed_metadata.file_type().is_symlink() || !seed_metadata.file_type().is_file() {
                return Err(seed_local(
                    "seed path must resolve to a regular file on the shared nfs export".to_string(),
                ));
            }
        }
    }
    let memory_shared = definition
        .hypervisor_tuning
        .as_ref()
        .and_then(|tuning| tuning.memory_shared)
        .unwrap_or(false);
    let memory_hugepages = definition
        .hypervisor_tuning
        .as_ref()
        .and_then(|tuning| tuning.memory_hugepages)
        .unwrap_or(false);
    if !memory_shared && !memory_hugepages {
        return Err(precondition(
            "MIGRATION_MEMORY_NOT_SHARED",
            format!(
                "vm {} must be created with memory_shared=true (or hugepages) for live migration",
                definition.id.as_str()
            ),
        ));
    }
    for network in &definition.networks {
        if !chv_common::is_safe_id(network.network_ref.as_str()) {
            return Err(ChvError::InvalidArgument {
                field: "network.network_ref".to_string(),
                reason: "unsafe network id".to_string(),
            });
        }
        let Some(l2) = network.l2.as_ref() else {
            return Err(precondition(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!(
                    "network {} uses the historical host-local CHV-DHCP topology and is not migratable",
                    network.network_ref
                ),
            ));
        };
        if !l2.migratable {
            return Err(precondition(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!(
                    "network {} is not migratable; live migration requires an access-mode L2 identity",
                    network.network_ref
                ),
            ));
        }
        if !matches!(l2.dhcp_mode.as_deref(), Some("external") | Some("none")) {
            return Err(precondition(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!(
                    "network {} uses CHV DHCP or has no explicit external/none DHCP mode; duplicate DHCP servers would result",
                    network.network_ref
                ),
            ));
        }
        if l2
            .l2_segment_id
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
        {
            return Err(precondition(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!(
                    "network {} declares no l2_segment_id; the broadcast domain cannot be proven identical on both hosts",
                    network.network_ref
                ),
            ));
        }
        if l2
            .uplink_iface
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
        {
            return Err(precondition(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!(
                    "network {} declares no uplink_iface; a migratable L2 network needs an access-mode uplink",
                    network.network_ref
                ),
            ));
        }
    }
    Ok(())
}

/// Deterministic operation id binding for one node-local migration role.
pub fn migration_operation_id(
    migration_id: &MigrationId,
    role: MigrationRole,
) -> Result<OperationId, ChvError> {
    let text = format!("migration:{}:{}", migration_id.as_str(), role.as_str());
    if text.len() > 200 {
        return Err(ChvError::InvalidArgument {
            field: "migration_id".to_string(),
            reason: "migration id is too long for a deterministic operation id".to_string(),
        });
    }
    OperationId::new(text)
}

/// Deterministic operation id binding for one dispatch-scoped cancellation
/// control targeting a migration role operation.
pub fn migration_cancel_operation_id(
    migration_id: &MigrationId,
    target_role: MigrationRole,
) -> Result<OperationId, ChvError> {
    let text = format!(
        "migration:{}:cancel:{}",
        migration_id.as_str(),
        target_role.as_str()
    );
    if text.len() > 200 {
        return Err(ChvError::InvalidArgument {
            field: "migration_id".to_string(),
            reason: "migration id is too long for a deterministic cancellation operation id"
                .to_string(),
        });
    }
    OperationId::new(text)
}

/// Validate a migration receiver/sender endpoint using the same structural
/// contract as the control plane: `tcp://<IPv4>:<port>` in the approved
/// migration receiver pool, never `0.0.0.0`, a hostname, userinfo, or a path.
pub const MIGRATION_RECEIVER_PORTS: std::ops::RangeInclusive<u16> = 49152..=49200;

pub fn parse_migration_receiver_url(
    receiver_url: &str,
) -> Result<(std::net::Ipv4Addr, u16), String> {
    let address = receiver_url
        .strip_prefix("tcp://")
        .ok_or_else(|| "receiver_url must use tcp://<ip>:<port>".to_string())?;
    let (host, port_text) = address
        .rsplit_once(':')
        .ok_or_else(|| format!("receiver_url {receiver_url:?} has no <ip>:<port> endpoint"))?;
    let host: std::net::Ipv4Addr = host
        .parse()
        .map_err(|_| format!("receiver_url {receiver_url:?} must name an IPv4 address"))?;
    if host.is_unspecified()
        || host.is_loopback()
        || host.is_multicast()
        || host.is_broadcast()
        || host.is_link_local()
    {
        return Err(format!(
            "receiver_url {receiver_url:?} must name a routable migration address"
        ));
    }
    let port: u16 = port_text
        .parse()
        .map_err(|_| format!("receiver_url {receiver_url:?} has an invalid port"))?;
    if port.to_string() != port_text {
        return Err(format!(
            "receiver_url {receiver_url:?} has a non-canonical port"
        ));
    }
    if !MIGRATION_RECEIVER_PORTS.contains(&port) {
        return Err(format!(
            "receiver_url {receiver_url:?} uses port {port}, outside the approved migration receiver range {}..={}",
            MIGRATION_RECEIVER_PORTS.start(),
            MIGRATION_RECEIVER_PORTS.end()
        ));
    }
    Ok((host, port))
}

pub fn validate_migration_receiver_url(
    receiver_url: &str,
) -> Result<(std::net::Ipv4Addr, u16), ChvError> {
    parse_migration_receiver_url(receiver_url).map_err(|reason| ChvError::Precondition {
        code: "MIGRATION_NETWORK_UNISOLATED".to_string(),
        reason,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct ResourceVersion(u64);

impl ResourceVersion {
    /// Convenience constant for the first valid resource version, for use
    /// instead of `ResourceVersion::new(1).expect(...)`.
    pub const ONE: Self = Self(1);

    pub fn new(value: u64) -> Result<Self, ChvError> {
        if value == 0 {
            return Err(ChvError::InvalidArgument {
                field: "resource_version".to_string(),
                reason: "must be greater than zero".to_string(),
            });
        }
        Ok(Self(value))
    }

    pub fn get(self) -> u64 {
        self.0
    }

    pub fn next(self) -> Result<Self, ChvError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or_else(|| ChvError::Conflict {
                resource: "resource_version".to_string(),
                id: self.0.to_string(),
            })
    }
}

impl<'de> Deserialize<'de> for ResourceVersion {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = u64::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestedPowerState {
    Running,
    Stopped,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedPowerState {
    Unknown,
    Created,
    Running,
    Stopped,
    Paused,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    CreateVm,
    UpdateVm,
    DeleteVm,
    StartVm,
    StopVm,
    RebootVm,
    PauseVm,
    ResumeVm,
    AttachVolume,
    DetachVolume,
    AttachNetwork,
    DetachNetwork,
    ReplaceNetworkAttachment,
    /// #1213: stopped-VM ISO media attach/detach (read-only raw disk).
    AttachIsoMedia,
    DetachIsoMedia,
    /// #1213: stopped-VM firmware boot-order hint update.
    UpdateBootOrder,
    SnapshotVolume,
    CloneVolume,
    DeleteVolume,
    DeleteVolumeSnapshot,
    CreateVolume,
    ResizeVolume,
    RestoreVolume,
    SnapshotVm,
    RestoreSnapshot,
    MigrateVm,
    CancelMigration,
    /// Journal-only diagnostic interrupt to a running guest. Never writes
    /// desired power state or bumps the VM resource version.
    InjectNmiVm,
}

impl OperationKind {
    /// Whether the operation is journaled against a volume subject rather
    /// than a VM subject (E04). Volume-subject operations never touch the
    /// VM desired-state axis and are not serialized behind unrelated VMs.
    pub fn is_volume_subject(self) -> bool {
        matches!(
            self,
            Self::SnapshotVolume
                | Self::CloneVolume
                | Self::DeleteVolume
                | Self::DeleteVolumeSnapshot
                | Self::CreateVolume
                | Self::ResizeVolume
                | Self::RestoreVolume
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    Accepted,
    Running,
    Succeeded,
    Failed,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnershipClass {
    CellHv,
    External,
    Unclaimed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryClass {
    OwnedRecoverable,
    OwnedInconsistent,
    Foreign,
    Ambiguous,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostIdentity {
    pub id: HostId,
    pub resource_version: ResourceVersion,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostCapabilities {
    /// Whether the full executable VM-definition CRUD/power surface is
    /// available. Compute-only `UpdateVm` (`PATCH /v1/vms/{vm_id}`) is
    /// executable without this flag; it only converges stopped/next-boot
    /// compute config and refuses running live changes. This flag stays
    /// false until the remaining definition and power surfaces are wired.
    pub vm_definitions: bool,
    pub power_start: bool,
    pub power_stop: bool,
    pub power_reboot: bool,
    /// Live CPU/memory hot-update capability. Stopped/next-boot compute
    /// convergence via `UpdateVm` does not make either flag true.
    pub live_update_vcpus: bool,
    pub live_update_memory: bool,
    pub event_watch: bool,
}

/// Reviewed CHV memory ceiling (1 TiB) shared with the create reservation
/// boundary. Reservations above this ceiling are rejected rather than rounded.
pub const MAX_SUPPORTED_MEMORY_BYTES: u64 = 1024 * 1024 * 1024 * 1024;

/// Stable refusal code for `virtio-mem`, which is recognized at parse time but
/// not executable in B4.1.
pub const COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED: &str =
    "COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED";
/// Stable refusal code when local/target runtime reservation support has not
/// been proven by the internal support-report fence.
pub const COMPUTE_RESERVATION_SUPPORT_UNPROVEN: &str = "COMPUTE_RESERVATION_SUPPORT_UNPROVEN";
/// Stable refusal code for cross-host migration of a reservation-bearing or
/// pending-resize VM in B4.1.
pub const COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED: &str =
    "COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED";
/// Stable refusal code when a persisted/runtime/snapshot reservation disagrees
/// with the durable definition or persisted config.
pub const COMPUTE_RESERVATION_CONFIG_MISMATCH: &str = "COMPUTE_RESERVATION_CONFIG_MISMATCH";
/// Stable refusal code when a reservation-bearing demand reaches a boundary
/// whose durable carrier cannot faithfully preserve and charge the reservation.
pub const COMPUTE_RESERVATION_DURABLE_CARRIER_UNAVAILABLE: &str =
    "COMPUTE_RESERVATION_DURABLE_CARRIER_UNAVAILABLE";

/// #1204 B4.2 stable refusal codes for the default-off gated live-compute
/// execution path. No public capability token is implied by these codes.
pub const LIVE_COMPUTE_UPDATE_FEATURE_DISABLED: &str = "LIVE_COMPUTE_UPDATE_FEATURE_DISABLED";
pub const LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN: &str = "LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN";
pub const LIVE_COMPUTE_UPDATE_CAS_REQUIRED: &str = "LIVE_COMPUTE_UPDATE_CAS_REQUIRED";
pub const LIVE_COMPUTE_UPDATE_RESERVATION_REQUIRED: &str =
    "LIVE_COMPUTE_UPDATE_RESERVATION_REQUIRED";
pub const LIVE_COMPUTE_UPDATE_RESERVATION_MISMATCH: &str =
    "LIVE_COMPUTE_UPDATE_RESERVATION_MISMATCH";
pub const LIVE_COMPUTE_UPDATE_SHRINK_UNSUPPORTED: &str = "LIVE_COMPUTE_UPDATE_SHRINK_UNSUPPORTED";
pub const LIVE_COMPUTE_UPDATE_OUT_OF_RESERVATION: &str = "LIVE_COMPUTE_UPDATE_OUT_OF_RESERVATION";
pub const LIVE_COMPUTE_UPDATE_METHOD_UNSUPPORTED: &str = "LIVE_COMPUTE_UPDATE_METHOD_UNSUPPORTED";
pub const LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS: &str = "LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS";
pub const LIVE_COMPUTE_UPDATE_STATE_UNSUPPORTED: &str = "LIVE_COMPUTE_UPDATE_STATE_UNSUPPORTED";
pub const LIVE_COMPUTE_UPDATE_GRANULARITY_UNPROVEN: &str =
    "LIVE_COMPUTE_UPDATE_GRANULARITY_UNPROVEN";
pub const LIVE_COMPUTE_UPDATE_PARTIAL: &str = "LIVE_COMPUTE_UPDATE_PARTIAL";

/// #1204 B4.2 durable live-compute event kinds over the existing Core
/// `events` table. No migration or schema column is added.
pub const LIVE_COMPUTE_PROGRESS_KIND: &str = "operation.live_compute.progress";
pub const LIVE_COMPUTE_RESULT_KIND: &str = "operation.live_compute.result";
pub const LIVE_COMPUTE_EVENT_PREFIX: &str = "operation.live_compute.";
pub const LIVE_COMPUTE_EVENT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveComputeDimension {
    Cpu,
    Memory,
}

impl LiveComputeDimension {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Memory => "memory",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveComputeProgressPhase {
    Send,
    Verified,
    Ambiguous,
}

impl LiveComputeProgressPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Verified => "verified",
            Self::Ambiguous => "ambiguous",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveComputeResultPhase {
    Partial,
    Ambiguous,
    Converged,
}

impl LiveComputeResultPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Partial => "partial",
            Self::Ambiguous => "ambiguous",
            Self::Converged => "converged",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveComputeProgressEvent {
    pub schema_version: u32,
    pub dimension: LiveComputeDimension,
    pub phase: LiveComputeProgressPhase,
    pub target: u64,
    pub observed: u64,
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl LiveComputeProgressEvent {
    pub fn validate(&self) -> Result<(), ChvError> {
        if self.schema_version != LIVE_COMPUTE_EVENT_SCHEMA_VERSION {
            return Err(ChvError::InvalidArgument {
                field: "live_compute.schema_version".to_string(),
                reason: format!("must equal {}", LIVE_COMPUTE_EVENT_SCHEMA_VERSION),
            });
        }
        if self.attempt == 0 {
            return Err(ChvError::InvalidArgument {
                field: "live_compute.attempt".to_string(),
                reason: "must be greater than zero".to_string(),
            });
        }
        if self.target == 0 || self.observed == 0 {
            return Err(ChvError::InvalidArgument {
                field: "live_compute.progress".to_string(),
                reason: "target and observed compute values must be greater than zero".to_string(),
            });
        }
        if self.observed > self.target {
            return Err(ChvError::InvalidArgument {
                field: "live_compute.progress".to_string(),
                reason: "growth-only live compute progress requires observed <= target".to_string(),
            });
        }
        validate_live_compute_event_detail(self.error_code.as_deref(), self.reason.as_deref())?;
        match self.phase {
            LiveComputeProgressPhase::Send if self.observed >= self.target => {
                return Err(ChvError::InvalidArgument {
                    field: "live_compute.progress".to_string(),
                    reason: "send progress is only valid for a dimension below target".to_string(),
                });
            }
            LiveComputeProgressPhase::Verified if self.observed != self.target => {
                return Err(ChvError::InvalidArgument {
                    field: "live_compute.progress".to_string(),
                    reason: "verified progress requires observed == target".to_string(),
                });
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveComputeResultTargets {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<u64>,
}

impl LiveComputeResultTargets {
    pub fn validate(&self) -> Result<(), ChvError> {
        if self.cpu.is_none() && self.memory.is_none() {
            return Err(ChvError::InvalidArgument {
                field: "live_compute.result.targets".to_string(),
                reason: "must carry at least one checked numeric compute target".to_string(),
            });
        }
        if self.cpu == Some(0) || self.memory == Some(0) {
            return Err(ChvError::InvalidArgument {
                field: "live_compute.result.targets".to_string(),
                reason: "targets must be greater than zero".to_string(),
            });
        }
        Ok(())
    }

    pub fn target_for(&self, dimension: LiveComputeDimension) -> Option<u64> {
        match dimension {
            LiveComputeDimension::Cpu => self.cpu,
            LiveComputeDimension::Memory => self.memory,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveComputeResultEvent {
    pub schema_version: u32,
    pub phase: LiveComputeResultPhase,
    pub confirmed_dimensions: Vec<LiveComputeDimension>,
    pub targets: LiveComputeResultTargets,
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl LiveComputeResultEvent {
    pub fn validate(&self) -> Result<(), ChvError> {
        if self.schema_version != LIVE_COMPUTE_EVENT_SCHEMA_VERSION {
            return Err(ChvError::InvalidArgument {
                field: "live_compute.schema_version".to_string(),
                reason: format!("must equal {}", LIVE_COMPUTE_EVENT_SCHEMA_VERSION),
            });
        }
        if self.attempt == 0 {
            return Err(ChvError::InvalidArgument {
                field: "live_compute.attempt".to_string(),
                reason: "must be greater than zero".to_string(),
            });
        }
        self.targets.validate()?;
        validate_live_compute_event_detail(self.error_code.as_deref(), self.reason.as_deref())?;
        if self.confirmed_dimensions.len() > 2 {
            return Err(ChvError::InvalidArgument {
                field: "live_compute.result.confirmed_dimensions".to_string(),
                reason: "must contain at most the two compute dimensions".to_string(),
            });
        }
        let mut seen = std::collections::BTreeSet::new();
        for dimension in &self.confirmed_dimensions {
            if !seen.insert(*dimension) {
                return Err(ChvError::InvalidArgument {
                    field: "live_compute.result.confirmed_dimensions".to_string(),
                    reason: "must not contain duplicate dimensions".to_string(),
                });
            }
            if self.targets.target_for(*dimension).is_none() {
                return Err(ChvError::InvalidArgument {
                    field: "live_compute.result.targets".to_string(),
                    reason: "must carry a checked target for every confirmed dimension".to_string(),
                });
            }
        }
        match self.phase {
            LiveComputeResultPhase::Converged => {
                if !seen.contains(&LiveComputeDimension::Cpu)
                    || !seen.contains(&LiveComputeDimension::Memory)
                    || self.targets.cpu.is_none()
                    || self.targets.memory.is_none()
                {
                    return Err(ChvError::InvalidArgument {
                        field: "live_compute.result".to_string(),
                        reason:
                            "converged is terminal only with both cpu and memory confirmed targets"
                                .to_string(),
                    });
                }
            }
            LiveComputeResultPhase::Partial => {
                if seen.is_empty() {
                    return Err(ChvError::InvalidArgument {
                        field: "live_compute.result".to_string(),
                        reason: "partial requires at least one confirmed dimension".to_string(),
                    });
                }
                if seen.contains(&LiveComputeDimension::Cpu)
                    && seen.contains(&LiveComputeDimension::Memory)
                {
                    return Err(ChvError::InvalidArgument {
                        field: "live_compute.result".to_string(),
                        reason: "partial cannot claim both dimensions confirmed; use converged or ambiguous"
                            .to_string(),
                    });
                }
            }
            LiveComputeResultPhase::Ambiguous => {}
        }
        Ok(())
    }
}

/// Bound and sanitize optional live-compute event detail. Events are durable
/// operation-visible metadata: never accept host paths, control characters, or
/// unbounded free text.
fn validate_live_compute_event_detail(
    error_code: Option<&str>,
    reason: Option<&str>,
) -> Result<(), ChvError> {
    if let Some(code) = error_code {
        if code.is_empty()
            || code.len() > 96
            || !code
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(ChvError::InvalidArgument {
                field: "live_compute.error_code".to_string(),
                reason: "must be a bounded uppercase/identifier token".to_string(),
            });
        }
    }
    if let Some(reason) = reason {
        if reason.is_empty()
            || reason.len() > 256
            || reason.contains('\0')
            || reason.contains('/')
            || reason.contains('\\')
            || reason.chars().any(char::is_control)
        {
            return Err(ChvError::InvalidArgument {
                field: "live_compute.reason".to_string(),
                reason: "must be bounded printable text with no host paths or control characters"
                    .to_string(),
            });
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveComputeEvent {
    Progress(LiveComputeProgressEvent),
    Result(LiveComputeResultEvent),
}

impl LiveComputeEvent {
    pub fn parse(kind: &str, payload: &serde_json::Value) -> Result<Option<Self>, ChvError> {
        match kind {
            LIVE_COMPUTE_PROGRESS_KIND => {
                let event: LiveComputeProgressEvent = serde_json::from_value(payload.clone())
                    .map_err(|error| ChvError::InvalidArgument {
                        field: "live_compute.progress".to_string(),
                        reason: format!("malformed progress payload: {error}"),
                    })?;
                event.validate()?;
                Ok(Some(Self::Progress(event)))
            }
            LIVE_COMPUTE_RESULT_KIND => {
                let event: LiveComputeResultEvent = serde_json::from_value(payload.clone())
                    .map_err(|error| ChvError::InvalidArgument {
                        field: "live_compute.result".to_string(),
                        reason: format!("malformed result payload: {error}"),
                    })?;
                event.validate()?;
                Ok(Some(Self::Result(event)))
            }
            other if other.starts_with(LIVE_COMPUTE_EVENT_PREFIX) => {
                Err(ChvError::InvalidArgument {
                    field: "live_compute.kind".to_string(),
                    reason: format!("unknown live compute event kind {other}"),
                })
            }
            _ => Ok(None),
        }
    }

    /// Only a validated `operation.live_compute.result` with
    /// `phase=converged` is terminal. Malformed, unknown, progress, partial,
    /// and ambiguous events all keep migration/inspection fail-closed.
    pub fn is_terminal_result(&self) -> bool {
        matches!(
            self,
            Self::Result(event) if event.phase == LiveComputeResultPhase::Converged
        )
    }
}

/// Fail-closed pending predicate for a single event shared by Core store and
/// CP migration fences. Unknown `operation.live_compute.*` kinds or malformed
/// payloads are pending; only a validated result `converged` event is not.
pub fn live_compute_event_keeps_pending(kind: &str, payload: &serde_json::Value) -> bool {
    if !kind.starts_with(LIVE_COMPUTE_EVENT_PREFIX) {
        return false;
    }
    match LiveComputeEvent::parse(kind, payload) {
        Ok(Some(event)) => !event.is_terminal_result(),
        _ => true,
    }
}

/// Aggregate fail-closed pending predicate over one operation's ordered live
/// compute events (kinds and payloads in durable sequence order).
///
/// A validated result `converged` is terminal only when it is the last valid
/// live-compute event, no malformed/unknown event was observed, and no
/// dimension carries an unresolved `send` or `ambiguous` progress marker.
/// This prevents a premature or malformed terminal marker from hiding
/// unresolved progress while allowing a complete verified history followed by
/// a converged result to be non-pending.
pub fn live_compute_event_sequence_keeps_pending(events: &[(String, serde_json::Value)]) -> bool {
    use std::collections::BTreeMap;
    let mut dimension_progress: BTreeMap<LiveComputeDimension, (LiveComputeProgressPhase, u64)> =
        BTreeMap::new();
    let mut terminal = false;
    let mut terminal_targets: Option<LiveComputeResultTargets> = None;
    for (kind, payload) in events {
        if !kind.starts_with(LIVE_COMPUTE_EVENT_PREFIX) {
            continue;
        }
        // Any event after a terminal marker reopens unresolved work.
        if terminal {
            return true;
        }
        match LiveComputeEvent::parse(kind, payload) {
            Ok(Some(LiveComputeEvent::Progress(progress))) => {
                dimension_progress.insert(progress.dimension, (progress.phase, progress.target));
            }
            Ok(Some(LiveComputeEvent::Result(result))) => match result.phase {
                LiveComputeResultPhase::Converged => {
                    // Every dimension must either have verified progress at
                    // the converged target or carry no progress marker (its
                    // target was already observed before any send). An
                    // ambiguous or still-pending send marker blocks terminal.
                    for dimension in [LiveComputeDimension::Cpu, LiveComputeDimension::Memory] {
                        if let Some((phase, target)) = dimension_progress.get(&dimension) {
                            if *phase != LiveComputeProgressPhase::Verified {
                                return true;
                            }
                            if result.targets.target_for(dimension) != Some(*target) {
                                return true;
                            }
                        }
                    }
                    terminal = true;
                    terminal_targets = Some(result.targets.clone());
                }
                LiveComputeResultPhase::Partial | LiveComputeResultPhase::Ambiguous => {}
            },
            Ok(None) => {}
            Err(_) => return true,
        }
    }
    // A converged result is terminal only when both checked targets are
    // present (LiveComputeResultEvent::validate already enforces this, kept
    // here defensively).
    if terminal {
        let Some(targets) = terminal_targets else {
            return true;
        };
        if targets.cpu.is_none() || targets.memory.is_none() {
            return true;
        }
    }
    !terminal
}

/// Deterministic idempotency key for a per-dimension progress event.
pub fn live_compute_progress_event_id(
    operation_id: &str,
    dimension: LiveComputeDimension,
    phase: LiveComputeProgressPhase,
    target: u64,
    observed: u64,
    attempt: u32,
) -> String {
    format!(
        "{operation_id}:live-compute:progress:{}:{}:target={target}:observed={observed}:attempt={attempt}",
        dimension.as_str(),
        phase.as_str()
    )
}

/// Deterministic idempotency key for the operation-level result event.
pub fn live_compute_result_event_id(
    operation_id: &str,
    phase: LiveComputeResultPhase,
    confirmed_dimensions: &[LiveComputeDimension],
    targets: &LiveComputeResultTargets,
    attempt: u32,
) -> String {
    let mut confirmed: Vec<&str> = confirmed_dimensions
        .iter()
        .map(|dimension| dimension.as_str())
        .collect();
    confirmed.sort_unstable();
    format!(
        "{operation_id}:live-compute:result:{}:confirmed={}:cpu={}:memory={}:attempt={attempt}",
        phase.as_str(),
        confirmed.join("+"),
        targets
            .cpu
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string()),
        targets
            .memory
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string()),
    )
}

/// Shared growth-only live transition validation used at Core admission and
/// runtime preflight. Keeps the B4.1 immutable reservation fields and rejects
/// shrink, out-of-reservation targets, unsupported methods, and unreserved
/// VMs with typed precondition codes.
pub fn validate_live_compute_transition(
    current: &ComputeSpec,
    target: &ComputeSpec,
) -> Result<(), ChvError> {
    if !current.has_reservation() || !target.has_reservation() {
        return Err(ChvError::Precondition {
            code: LIVE_COMPUTE_UPDATE_RESERVATION_REQUIRED.to_string(),
            reason: "live compute update requires a create-time B4.1 compute reservation"
                .to_string(),
        });
    }
    if !current.same_reservation(target) {
        return Err(ChvError::Precondition {
            code: LIVE_COMPUTE_UPDATE_RESERVATION_MISMATCH.to_string(),
            reason: "live compute update cannot change immutable reservation fields (max_vcpus, max_memory_bytes, memory_hotplug_method)"
                .to_string(),
        });
    }
    if matches!(
        target.memory_hotplug_method,
        Some(MemoryHotplugMethod::VirtioMem)
    ) {
        return Err(ChvError::Precondition {
            code: LIVE_COMPUTE_UPDATE_METHOD_UNSUPPORTED.to_string(),
            reason: "memory_hotplug_method 'virtio-mem' is recognized but unsupported for live compute updates; only explicit acpi reservations are accepted"
                .to_string(),
        });
    }
    if target.vcpus < current.vcpus || target.memory_bytes < current.memory_bytes {
        return Err(ChvError::Precondition {
            code: LIVE_COMPUTE_UPDATE_SHRINK_UNSUPPORTED.to_string(),
            reason:
                "live compute update is growth-only; shrink requires a stopped/next-boot update"
                    .to_string(),
        });
    }
    // B4.1 reservations require strict positive headroom: live growth must
    // stay below the immutable ceiling, never consume it to zero headroom.
    if target.vcpus >= current.effective_max_vcpus() {
        return Err(ChvError::Precondition {
            code: LIVE_COMPUTE_UPDATE_OUT_OF_RESERVATION.to_string(),
            reason: format!(
                "target vcpus {} must remain below immutable reservation max_vcpus {} (strict positive headroom)",
                target.vcpus,
                current.effective_max_vcpus()
            ),
        });
    }
    if target.memory_bytes >= current.effective_max_memory_bytes() {
        return Err(ChvError::Precondition {
            code: LIVE_COMPUTE_UPDATE_OUT_OF_RESERVATION.to_string(),
            reason: format!(
                "target memory_bytes {} must remain below immutable reservation max_memory_bytes {} (strict positive headroom)",
                target.memory_bytes,
                current.effective_max_memory_bytes()
            ),
        });
    }
    if target.memory_bytes > current.memory_bytes
        && target.memory_hotplug_method != Some(MemoryHotplugMethod::Acpi)
    {
        return Err(ChvError::Precondition {
            code: LIVE_COMPUTE_UPDATE_METHOD_UNSUPPORTED.to_string(),
            reason: "live memory growth requires an explicit validated acpi memory reservation"
                .to_string(),
        });
    }
    target.validate().map_err(|error| match error {
        ChvError::Precondition { code, reason }
            if code == COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED =>
        {
            ChvError::Precondition {
                code: LIVE_COMPUTE_UPDATE_METHOD_UNSUPPORTED.to_string(),
                reason,
            }
        }
        other => other,
    })?;
    Ok(())
}

/// Additive reservation field names on domain `ComputeSpec` and agent/CP
/// `VmSpec` JSON. Raw JSON boundaries use this list to fail closed before a
/// tolerant deserializer can silently discard supplied reservation fields.
pub const COMPUTE_RESERVATION_JSON_FIELDS: [&str; 3] =
    ["max_vcpus", "max_memory_bytes", "memory_hotplug_method"];

/// Returns true when a raw JSON object supplies any reservation field, even if
/// the value is null or malformed. Callers must refuse fail-closed before
/// tolerant deserialization or placement when the boundary has no durable
/// reservation carrier.
pub fn json_has_compute_reservation_fields(value: &serde_json::Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    COMPUTE_RESERVATION_JSON_FIELDS
        .iter()
        .any(|field| object.contains_key(*field))
}

/// Byte-oriented counterpart for raw `vm_spec_json` / `spec_json` carriers.
/// Invalid JSON returns false here so the caller's existing parse error path
/// remains responsible for syntax diagnostics.
pub fn json_bytes_have_compute_reservation_fields(bytes: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .map(|value| json_has_compute_reservation_fields(&value))
        .unwrap_or(false)
}

/// Effective ceiling demand used by admission/placement accounting. The
/// reservation is an accounting ceiling, not an overcommit policy or
/// host-allocation guarantee.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeReservationDemand {
    pub effective_max_vcpus: u32,
    pub effective_max_memory_bytes: u64,
}

/// Shared effective-demand projection. Absent reservation fields project the
/// current allocation; supplied ceilings are charged verbatim.
pub fn project_compute_reservation_demand(
    vcpus: u32,
    memory_bytes: u64,
    max_vcpus: Option<u32>,
    max_memory_bytes: Option<u64>,
) -> ComputeReservationDemand {
    ComputeReservationDemand {
        effective_max_vcpus: max_vcpus.unwrap_or(vcpus),
        effective_max_memory_bytes: max_memory_bytes.unwrap_or(memory_bytes),
    }
}

/// Project signed placement accounting inputs through the shared effective
/// demand helper. Non-positive inputs are returned unchanged so the placement
/// request validator retains its existing refusal path.
pub fn project_placement_compute_demand(
    vcpus: i64,
    memory_bytes: i64,
    max_vcpus: Option<u32>,
    max_memory_bytes: Option<u64>,
) -> Result<(i64, i64), ChvError> {
    if vcpus <= 0 || memory_bytes <= 0 {
        return Ok((vcpus, memory_bytes));
    }
    let vcpus = u32::try_from(vcpus).map_err(|_| ChvError::InvalidArgument {
        field: "compute.vcpus".to_string(),
        reason: "current vCPU count overflows placement accounting".to_string(),
    })?;
    let memory_bytes = u64::try_from(memory_bytes).map_err(|_| ChvError::InvalidArgument {
        field: "compute.memory_bytes".to_string(),
        reason: "current memory bytes overflow placement accounting".to_string(),
    })?;
    project_compute_reservation_demand(vcpus, memory_bytes, max_vcpus, max_memory_bytes)
        .to_placement_i64()
}

impl ComputeReservationDemand {
    /// Checked conversion into the control-plane placement request's signed
    /// 64-bit accounting columns.
    pub fn to_placement_i64(self) -> Result<(i64, i64), ChvError> {
        let cpu = i64::from(self.effective_max_vcpus);
        let memory = i64::try_from(self.effective_max_memory_bytes).map_err(|_| {
            ChvError::InvalidArgument {
                field: "compute.max_memory_bytes".to_string(),
                reason: "effective memory ceiling overflows placement accounting".to_string(),
            }
        })?;
        Ok((cpu, memory))
    }
}

/// Canonical domain memory hotplug method. Domain JSON uses lowercase values;
/// the Cloud Hypervisor PascalCase spelling is emitted only at the runtime
/// payload boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MemoryHotplugMethod {
    #[serde(rename = "acpi")]
    Acpi,
    #[serde(rename = "virtio-mem")]
    VirtioMem,
}

impl MemoryHotplugMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Acpi => "acpi",
            Self::VirtioMem => "virtio-mem",
        }
    }

    /// Cloud Hypervisor v53 payload spelling. B4.1 must reject `VirtioMem`
    /// before payload construction; the mapping exists so strict snapshot
    /// normalization and runtime validation can identify it fail-closed.
    pub const fn cloud_hypervisor_spelling(self) -> &'static str {
        match self {
            Self::Acpi => "Acpi",
            Self::VirtioMem => "VirtioMem",
        }
    }

    pub const fn is_supported(self) -> bool {
        matches!(self, Self::Acpi)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawComputeSpec")]
pub struct ComputeSpec {
    pub vcpus: u32,
    pub memory_bytes: u64,
    /// ADR-055 slice 1 explicit guest CPU topology. `None` preserves the
    /// historical payload bytes (no `cpus.topology` key unless the legacy
    /// nested-CPU override synthesizes one at runtime).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topology: Option<CpuTopology>,
    /// ADR-055 slice 1 explicit `cpus.core_scheduling` policy. `None`
    /// preserves the historical payload bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_scheduling: Option<CoreScheduling>,
    /// B4.1 create-time vCPU ceiling. Absent means unreserved
    /// (`effective_max_vcpus == vcpus`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_vcpus: Option<u32>,
    /// B4.1 create-time memory ceiling. Absent means unreserved
    /// (`effective_max_memory_bytes == memory_bytes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_memory_bytes: Option<u64>,
    /// B4.1 create-time memory hotplug method. Canonicalized to `Some(Acpi)`
    /// when memory headroom is requested without an explicit method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_hotplug_method: Option<MemoryHotplugMethod>,
}

impl ComputeSpec {
    pub fn new(vcpus: u32, memory_bytes: u64) -> Result<Self, ChvError> {
        Self::new_with_placement(vcpus, memory_bytes, None, None)
    }

    pub fn new_with_placement(
        vcpus: u32,
        memory_bytes: u64,
        topology: Option<CpuTopology>,
        core_scheduling: Option<CoreScheduling>,
    ) -> Result<Self, ChvError> {
        Self::new_with_reservation(
            vcpus,
            memory_bytes,
            topology,
            core_scheduling,
            None,
            None,
            None,
        )
    }

    /// Reservation-aware constructor used by adapters. An omitted method with
    /// positive memory headroom canonicalizes to explicit `acpi`; zero
    /// headroom or unsupported methods are rejected by [`Self::validate`].
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_reservation(
        vcpus: u32,
        memory_bytes: u64,
        topology: Option<CpuTopology>,
        core_scheduling: Option<CoreScheduling>,
        max_vcpus: Option<u32>,
        max_memory_bytes: Option<u64>,
        memory_hotplug_method: Option<MemoryHotplugMethod>,
    ) -> Result<Self, ChvError> {
        let memory_hotplug_method = canonicalize_memory_hotplug_method(
            memory_bytes,
            max_memory_bytes,
            memory_hotplug_method,
        );
        let value = Self {
            vcpus,
            memory_bytes,
            topology,
            core_scheduling,
            max_vcpus,
            max_memory_bytes,
            memory_hotplug_method,
        };
        value.validate()?;
        Ok(value)
    }

    pub const fn effective_max_vcpus(&self) -> u32 {
        match self.max_vcpus {
            Some(max) => max,
            None => self.vcpus,
        }
    }

    pub const fn effective_max_memory_bytes(&self) -> u64 {
        match self.max_memory_bytes {
            Some(max) => max,
            None => self.memory_bytes,
        }
    }

    /// Project this definition's effective demand for admission/placement.
    pub const fn reservation_demand(&self) -> ComputeReservationDemand {
        ComputeReservationDemand {
            effective_max_vcpus: self.effective_max_vcpus(),
            effective_max_memory_bytes: self.effective_max_memory_bytes(),
        }
    }

    pub const fn has_reservation(&self) -> bool {
        self.max_vcpus.is_some()
            || self.max_memory_bytes.is_some()
            || self.memory_hotplug_method.is_some()
    }

    /// Immutable reservation fields equality used by `UpdateVm` admission.
    pub fn same_reservation(&self, other: &Self) -> bool {
        self.max_vcpus == other.max_vcpus
            && self.max_memory_bytes == other.max_memory_bytes
            && self.memory_hotplug_method == other.memory_hotplug_method
    }

    /// Checked memory hotplug headroom (`max_memory_bytes - memory_bytes`).
    /// Returns `Ok(None)` when memory is unreserved.
    pub fn checked_memory_hotplug_headroom_bytes(&self) -> Result<Option<u64>, ChvError> {
        let Some(max_memory_bytes) = self.max_memory_bytes else {
            return Ok(None);
        };
        let headroom = max_memory_bytes
            .checked_sub(self.memory_bytes)
            .ok_or_else(|| ChvError::InvalidArgument {
                field: "compute.max_memory_bytes".to_string(),
                reason: "must be greater than compute.memory_bytes".to_string(),
            })?;
        if headroom == 0 {
            return Err(ChvError::InvalidArgument {
                field: "compute.max_memory_bytes".to_string(),
                reason: "must reserve positive headroom above compute.memory_bytes".to_string(),
            });
        }
        Ok(Some(headroom))
    }

    pub fn validate(&self) -> Result<(), ChvError> {
        // Recognize `virtio-mem` as a typed unsupported refusal before any
        // other reservation-coherence/bounds error so callers always receive
        // the stable unsupported code for this method.
        if matches!(
            self.memory_hotplug_method,
            Some(MemoryHotplugMethod::VirtioMem)
        ) {
            return Err(ChvError::Precondition {
                code: COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED.to_string(),
                reason: "memory_hotplug_method 'virtio-mem' is recognized but unsupported in B4.1; only explicit acpi reservations are accepted"
                    .to_string(),
            });
        }
        if self.vcpus == 0 {
            return Err(ChvError::InvalidArgument {
                field: "compute.vcpus".to_string(),
                reason: "must be greater than zero".to_string(),
            });
        }
        validate_vcpu_count(self.vcpus)?;
        if self.memory_bytes == 0 {
            return Err(ChvError::InvalidArgument {
                field: "compute.memory_bytes".to_string(),
                reason: "must be greater than zero".to_string(),
            });
        }
        if let Some(max_vcpus) = self.max_vcpus {
            if max_vcpus <= self.vcpus {
                return Err(ChvError::InvalidArgument {
                    field: "compute.max_vcpus".to_string(),
                    reason:
                        "must be greater than compute.vcpus (explicit zero headroom is invalid)"
                            .to_string(),
                });
            }
            if max_vcpus > MAX_SUPPORTED_VCPUS {
                return Err(ChvError::InvalidArgument {
                    field: "compute.max_vcpus".to_string(),
                    reason: format!("must not exceed {MAX_SUPPORTED_VCPUS} on this target"),
                });
            }
        }
        if let Some(max_memory_bytes) = self.max_memory_bytes {
            if max_memory_bytes <= self.memory_bytes {
                return Err(ChvError::InvalidArgument {
                    field: "compute.max_memory_bytes".to_string(),
                    reason:
                        "must be greater than compute.memory_bytes (explicit zero headroom is invalid)"
                            .to_string(),
                });
            }
            if max_memory_bytes > MAX_SUPPORTED_MEMORY_BYTES {
                return Err(ChvError::InvalidArgument {
                    field: "compute.max_memory_bytes".to_string(),
                    reason: format!("must not exceed {MAX_SUPPORTED_MEMORY_BYTES} bytes (1 TiB)"),
                });
            }
            self.checked_memory_hotplug_headroom_bytes()?;
        }
        match self.memory_hotplug_method {
            Some(MemoryHotplugMethod::VirtioMem) => {
                return Err(ChvError::Precondition {
                    code: COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED.to_string(),
                    reason: "memory_hotplug_method 'virtio-mem' is recognized but unsupported in B4.1; only explicit acpi reservations are accepted"
                        .to_string(),
                });
            }
            Some(MemoryHotplugMethod::Acpi) => {
                if self.max_memory_bytes.is_none() {
                    return Err(ChvError::InvalidArgument {
                        field: "compute.memory_hotplug_method".to_string(),
                        reason: "explicit memory_hotplug_method requires positive max_memory_bytes headroom"
                            .to_string(),
                    });
                }
            }
            None => {
                if self.max_memory_bytes.is_some() {
                    return Err(ChvError::InvalidArgument {
                        field: "compute.memory_hotplug_method".to_string(),
                        reason:
                            "a memory reservation must carry the canonical explicit 'acpi' method"
                                .to_string(),
                    });
                }
            }
        }
        if let Some(topology) = &self.topology {
            chv_common::hypervisor::validate_cpu_topology(topology, self.effective_max_vcpus())
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "compute.topology".to_string(),
                    reason,
                })?;
        }
        Ok(())
    }
}

fn canonicalize_memory_hotplug_method(
    memory_bytes: u64,
    max_memory_bytes: Option<u64>,
    method: Option<MemoryHotplugMethod>,
) -> Option<MemoryHotplugMethod> {
    match method {
        Some(method) => Some(method),
        None if max_memory_bytes.is_some_and(|max| max > memory_bytes) => {
            Some(MemoryHotplugMethod::Acpi)
        }
        None => None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawComputeSpec {
    vcpus: u32,
    memory_bytes: u64,
    #[serde(default)]
    topology: Option<CpuTopology>,
    #[serde(default)]
    core_scheduling: Option<CoreScheduling>,
    #[serde(default)]
    max_vcpus: Option<u32>,
    #[serde(default)]
    max_memory_bytes: Option<u64>,
    #[serde(default)]
    memory_hotplug_method: Option<MemoryHotplugMethod>,
    /// Named-profile input resolved at the boundary. Never serialized into the
    /// durable definition; only the resolved explicit fields are stored.
    #[serde(default)]
    profile: Option<PerformanceProfile>,
}

impl TryFrom<RawComputeSpec> for ComputeSpec {
    type Error = ChvError;

    fn try_from(raw: RawComputeSpec) -> Result<Self, Self::Error> {
        if raw.profile.is_some() && (raw.topology.is_some() || raw.core_scheduling.is_some()) {
            return Err(ChvError::InvalidArgument {
                field: "compute.profile".to_string(),
                reason: "profile cannot be combined with explicit topology or core_scheduling"
                    .to_string(),
            });
        }
        let placement = if raw.profile.is_some() {
            resolve_cpu_placement(raw.vcpus, raw.profile, raw.topology, raw.core_scheduling)?
        } else {
            ResolvedCpuPlacement {
                topology: raw.topology,
                core_scheduling: raw.core_scheduling,
            }
        };
        Self::new_with_reservation(
            raw.vcpus,
            raw.memory_bytes,
            placement.topology,
            placement.core_scheduling,
            raw.max_vcpus,
            raw.max_memory_bytes,
            raw.memory_hotplug_method,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawStorageAttachmentRef")]
pub struct StorageAttachmentRef {
    pub attachment_id: String,
    pub storage_ref: String,
    pub read_only: bool,
    /// Provisioning hint for executors that create-on-open the backing
    /// volume (e.g. stord local volumes): the volume's size. Absent means
    /// the referenced storage must already exist at its configured size.
    pub size_bytes: Option<u64>,
    /// Provisioning hint: seed the volume's content from this image path on
    /// first open. Absent means no seeding.
    pub seed_from: Option<String>,
    /// Stord backend class for this attachment's volume opens (#379 PR 2,
    /// the A7 field): the per-volume dispatch class the executor threads
    /// into `open_volume`, absent meaning the executor's node-level
    /// default (historically `"local"`). `Option` +
    /// `#[serde(default)]`/`skip_serializing_if` is REQUIRED here, not
    /// merely belt-and-braces: the struct carries
    /// `#[serde(deny_unknown_fields, try_from = "RawStorageAttachmentRef")]`,
    /// so a bare additive field would make a mixed-version fleet reject
    /// the whole Core definition — a definition WITHOUT the field (every
    /// pre-#379 journal entry) must keep deserializing, and one WITH it
    /// must too. Journal compatibility is therefore upgrade-only, the
    /// same recorded posture as `firewall_policy_json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_class: Option<String>,
    /// Validated `nfs` export identity (ADR-031, E07): the agent-observed
    /// mount root, the export's `f_fsid`, and whether the volume may be
    /// live-migrated. These three travel together or not at all — see
    /// [`Self::validate`].
    ///
    /// These are `Option` + `#[serde(default)]` for the same journal
    /// compatibility reason as `backend_class`: this struct denies unknown
    /// fields and deserializes through `RawStorageAttachmentRef`, so every
    /// pre-E07 definition (no key) must keep parsing, and an
    /// identity-bearing definition must round-trip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nfs_mount_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nfs_fsid: Option<String>,
    /// Declared image format (`raw`/`qcow2`). It is part of the `nfs`
    /// export identity and, since #984, also the generic top-level
    /// declaration for every class — so it may appear without the other
    /// export fields. An `nfs` attachment that omits it is refused at the
    /// open seam, which requires all four values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migratable: Option<bool>,
    /// O_DIRECT intent carried from the CP's `vm.create` disk `direct`
    /// flag (ADR-031 §3, E07.2d). The CP sets `true` iff the volume is a
    /// migratable `nfs` volume; absent means the historical buffered
    /// open. The executor never infers it from the class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct: Option<bool>,
    /// Explicit stord locator carried by an attach request (#533, E07).
    ///
    /// The legacy attach carrier sends a standalone data volume's relative
    /// `{volume_id}.img` locator so the open targets the exact file the
    /// create carrier minted under stord's data dir, rather than the VM-dir
    /// default (which would mint a second, orphaned file). Absent — every
    /// create definition and every embedded attachment — keeps the
    /// historical class/VM-dir locator derivation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    /// #1258: validated per-disk I/O QoS (Cloud Hypervisor token buckets).
    /// Absent keeps historical carrier bytes identical; an all-absent object
    /// normalizes to `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qos: Option<chv_common::disk_qos::DiskQos>,
}

impl StorageAttachmentRef {
    pub fn validate(&self) -> Result<(), ChvError> {
        require_safe_id(&self.attachment_id, "storage.attachment_id")?;
        require_safe_id(&self.storage_ref, "storage.storage_ref")?;
        if let Some(size_bytes) = self.size_bytes {
            if size_bytes == 0 {
                return Err(ChvError::InvalidArgument {
                    field: "storage.size_bytes".to_string(),
                    reason: "must be greater than zero when present".to_string(),
                });
            }
        }
        if let Some(seed_from) = &self.seed_from {
            require_non_empty("storage.seed_from", seed_from)?;
        }
        if let Some(backend_class) = &self.backend_class {
            require_non_empty("storage.backend_class", backend_class)?;
        }
        // The `nfs` export identity is an all-or-nothing triple: a partial
        // identity would let the executor open with a mount path but no
        // fsid (or vice versa), so it is carried all-or-nothing.
        // `image_type` is excluded (#984): it is also the generic declared
        // format for non-`nfs` classes, so it may travel alone. An `nfs`
        // attachment that omits it is refused at the open seam
        // (`nfs_attachment_identity`), which requires all four values.
        let identity_present = [
            self.nfs_mount_path.is_some(),
            self.nfs_fsid.is_some(),
            self.migratable.is_some(),
        ];
        let identity_count = identity_present.iter().filter(|present| **present).count();
        if identity_count != 0 && identity_count != identity_present.len() {
            return Err(ChvError::InvalidArgument {
                field: "storage.nfs_mount_path".to_string(),
                reason: "the nfs export identity (nfs_mount_path, nfs_fsid, migratable) \
                         must be carried all-or-nothing"
                    .to_string(),
            });
        }
        if let Some(nfs_mount_path) = &self.nfs_mount_path {
            require_non_empty("storage.nfs_mount_path", nfs_mount_path)?;
        }
        if let Some(nfs_fsid) = &self.nfs_fsid {
            require_non_empty("storage.nfs_fsid", nfs_fsid)?;
        }
        if let Some(image_type) = &self.image_type {
            require_non_empty("storage.image_type", image_type)?;
        }
        if let Some(locator) = &self.locator {
            require_non_empty("storage.locator", locator)?;
        }
        if let Some(qos) = &self.qos {
            qos.validate().map_err(|reason| ChvError::InvalidArgument {
                field: "storage.qos".to_string(),
                reason,
            })?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStorageAttachmentRef {
    attachment_id: String,
    storage_ref: String,
    read_only: bool,
    #[serde(default)]
    size_bytes: Option<u64>,
    #[serde(default)]
    seed_from: Option<String>,
    /// #379 PR 2 (A7): mirrored from [`StorageAttachmentRef`] — the
    /// `try_from` deserialization path goes through this raw struct, so
    /// the field must be `#[serde(default)]` here for a pre-#379
    /// definition (no `backend_class` key) to keep parsing under
    /// `deny_unknown_fields`.
    #[serde(default)]
    backend_class: Option<String>,
    /// Mirrored from [`StorageAttachmentRef`] for the same `try_from`
    /// compatibility reason; see the field docs there.
    #[serde(default)]
    nfs_mount_path: Option<String>,
    #[serde(default)]
    nfs_fsid: Option<String>,
    #[serde(default)]
    image_type: Option<String>,
    #[serde(default)]
    migratable: Option<bool>,
    #[serde(default)]
    direct: Option<bool>,
    #[serde(default)]
    locator: Option<String>,
    #[serde(default)]
    qos: Option<chv_common::disk_qos::DiskQos>,
}

impl TryFrom<RawStorageAttachmentRef> for StorageAttachmentRef {
    type Error = ChvError;

    fn try_from(raw: RawStorageAttachmentRef) -> Result<Self, Self::Error> {
        let value = Self {
            attachment_id: raw.attachment_id,
            storage_ref: raw.storage_ref,
            read_only: raw.read_only,
            size_bytes: raw.size_bytes,
            seed_from: raw.seed_from,
            backend_class: raw.backend_class,
            nfs_mount_path: raw.nfs_mount_path,
            nfs_fsid: raw.nfs_fsid,
            image_type: raw.image_type,
            migratable: raw.migratable,
            direct: raw.direct,
            locator: raw.locator,
            qos: chv_common::disk_qos::DiskQos::normalize_option(raw.qos),
        };
        value.validate()?;
        Ok(value)
    }
}

/// Maximum accepted ISO media source path length in bytes.
pub const MAX_ISO_MEDIA_PATH_BYTES: usize = 4096;

/// Validate the structural syntax of a node-local ISO media source path.
///
/// Pure/domain-level syntax only: the node runtime authoritatively checks the
/// configured media-root allowlist, canonicalization, symlink containment,
/// regular-file type, readability, and ISO9660/UDF signature under the VM
/// lifecycle lock immediately before use.
pub fn validate_iso_media_source_path(value: &str, field: &str) -> Result<(), ChvError> {
    if value.is_empty() {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: "must not be empty".to_string(),
        });
    }
    if value.len() > MAX_ISO_MEDIA_PATH_BYTES {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: format!("must be at most {MAX_ISO_MEDIA_PATH_BYTES} bytes"),
        });
    }
    if !value.starts_with('/') {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: "must be an absolute node-local path (relative paths and URLs are rejected)"
                .to_string(),
        });
    }
    if value.starts_with("//") {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: "must not begin with a double slash".to_string(),
        });
    }
    if value.ends_with('/') || value == "/" {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: "must name a regular file, not a directory".to_string(),
        });
    }
    if value.contains('\\') || value.contains("://") {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: "must be an absolute node-local path without URL or backslash syntax"
                .to_string(),
        });
    }
    if value.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: "must not contain NUL or control characters".to_string(),
        });
    }
    for component in value[1..].split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(ChvError::InvalidArgument {
                field: field.to_string(),
                reason: "must not contain empty, '.' or '..' path components".to_string(),
            });
        }
    }
    Ok(())
}

/// #1213: one read-only ISO media attachment (ordinary read-only raw disk).
///
/// `read_only` is not a field: the attachment is read-only by definition.
/// Unknown fields (including a caller-supplied `read_only`) are rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IsoMediaAttachmentRef {
    pub attachment_id: String,
    pub source_path: String,
}

impl IsoMediaAttachmentRef {
    pub fn validate(&self) -> Result<(), ChvError> {
        require_safe_network_attachment_id(&self.attachment_id, "media.attachment_id")?;
        validate_iso_media_source_path(&self.source_path, "media.source_path")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawNetworkAttachmentRef")]
pub struct NetworkAttachmentRef {
    pub attachment_id: String,
    pub network_ref: String,
    pub mac_address: Option<String>,
    /// Per-NIC addressing for networks with control-plane-assigned addresses
    /// (internal IPAM). Absent means the executor's topology defaults apply.
    pub addressing: Option<NicAddressing>,
    /// Operator-configured firewall policy for the network — the
    /// `network_desired_state.firewall_rules_json` snapshot taken when the
    /// control plane built this spec (#355). The executor applies it via nwd
    /// after the network's topology is ensured, so default-deny + the
    /// operator's rules materialize when a network is used. An absent or
    /// empty snapshot resolves to the shared DP4 baseline
    /// (DHCP/DNS/conntrack allows + default-deny) at the attach path
    /// (#355 PR 3) — the pre-DP4 bare-table skip and the #360
    /// never-apply cutoff are both gone.
    ///
    /// Journal compatibility is upgrade-only: entries written by newer
    /// binaries (carrying this field) are rejected by older binaries
    /// (`deny_unknown_fields`); old entries without it keep parsing.
    pub firewall_policy_json: Option<String>,
    /// E03 access-mode L2 identity (ADR-032). Absent for the historical
    /// untagged, CHV-DHCP, MTU-default tenant topology; omitted from the
    /// serialized bytes when absent so pre-E03 definitions stay
    /// byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l2: Option<NetworkAttachmentL2>,
}

/// E03 access-mode identity carried on every NIC attached to the network.
///
/// This is network-scoped data echoed on the NIC because the Core runtime's
/// per-NIC attach is the only place it realizes topology in core-managed
/// mode. Empty strings normalize to `None`, matching the existing
/// [`NetworkAttachmentRef::firewall_policy_json`] convention.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkAttachmentL2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vlan_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uplink_iface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l2_segment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtu: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dhcp_mode: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub migratable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// Addressing assigned by the control plane for one NIC: the VM's address in
/// the network, the network's CIDR, and its gateway. When addressing is
/// present `ip_address` must be non-empty (validation rejects an assigned
/// NIC without an address); `cidr` and `gateway` may be empty, and the
/// executor defaults an empty CIDR to the topology default exactly like
/// the legacy reconcile path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NicAddressing {
    pub ip_address: String,
    pub cidr: String,
    pub gateway: String,
}

impl NicAddressing {
    /// Validate the addressing tuple against the shared canonical IPv4/CIDR
    /// rules. Legacy VM definitions that carry only a guest IP (both `cidr`
    /// and `gateway` empty) remain accepted for the runtime's historical
    /// topology-default path, but the IP itself must still be canonical.
    /// Any definition that carries a CIDR or gateway must supply both and
    /// pass the full subnet/network/broadcast/reserved/distinctness checks.
    pub fn validate(&self) -> Result<(), ChvError> {
        require_non_empty("network.addressing.ip_address", &self.ip_address)?;
        if self.cidr.is_empty() && self.gateway.is_empty() {
            if chv_common::parse_canonical_ipv4_address(&self.ip_address).is_err() {
                return Err(ChvError::InvalidArgument {
                    field: "network.addressing.ip_address".to_string(),
                    reason: format!("invalid canonical IPv4 address '{}'", self.ip_address),
                });
            }
            return Ok(());
        }
        chv_common::validate_ipv4_addressing(&self.ip_address, &self.cidr, &self.gateway).map_err(
            |reason| ChvError::InvalidArgument {
                field: "network.addressing".to_string(),
                reason,
            },
        )
    }
}

impl NetworkAttachmentRef {
    pub fn validate(&self) -> Result<(), ChvError> {
        require_safe_network_attachment_id(&self.attachment_id, "network.attachment_id")?;
        require_safe_network_attachment_id(&self.network_ref, "network.network_ref")?;
        if let Some(mac_address) = &self.mac_address {
            require_canonical_mac_address(mac_address, "network.mac_address")?;
        }
        if let Some(addressing) = &self.addressing {
            addressing.validate()?;
        }
        if let Some(l2) = &self.l2 {
            l2.validate()?;
        }
        Ok(())
    }
}

impl NetworkAttachmentL2 {
    pub fn normalize(mut self) -> Option<Self> {
        let normalize = |value: Option<String>| {
            value.and_then(|value| (!value.trim().is_empty()).then(|| value.trim().to_string()))
        };
        self.uplink_iface = normalize(self.uplink_iface);
        self.l2_segment_id = normalize(self.l2_segment_id);
        self.dhcp_mode = normalize(self.dhcp_mode);
        self.role = normalize(self.role);
        let empty = self.vlan_id.is_none()
            && self.uplink_iface.is_none()
            && self.l2_segment_id.is_none()
            && self.mtu.is_none()
            && self.dhcp_mode.is_none()
            && !self.migratable
            && self.role.is_none();
        (!empty).then_some(self)
    }

    pub fn validate(&self) -> Result<(), ChvError> {
        if let Some(vlan_id) = self.vlan_id {
            if !(1..=4094).contains(&vlan_id) {
                return Err(ChvError::InvalidArgument {
                    field: "network.l2.vlan_id".to_string(),
                    reason: "must be within 1-4094".to_string(),
                });
            }
        }
        if let Some(mtu) = self.mtu {
            if !(1280..=9000).contains(&mtu) {
                return Err(ChvError::InvalidArgument {
                    field: "network.l2.mtu".to_string(),
                    reason: "must be within 1280-9000".to_string(),
                });
            }
        }
        for (field, value) in [
            ("network.l2.uplink_iface", self.uplink_iface.as_deref()),
            ("network.l2.l2_segment_id", self.l2_segment_id.as_deref()),
            ("network.l2.dhcp_mode", self.dhcp_mode.as_deref()),
            ("network.l2.role", self.role.as_deref()),
        ] {
            if let Some(value) = value {
                require_non_empty(field, value)?;
            }
        }
        let needs_uplink = self.vlan_id.is_some()
            || self.migratable
            || self.l2_segment_id.is_some()
            || self.role.as_deref().is_some_and(|role| role != "tenant");
        if needs_uplink && self.uplink_iface.is_none() {
            return Err(ChvError::InvalidArgument {
                field: "network.l2.uplink_iface".to_string(),
                reason: "an access-mode/cluster network requires an uplink".to_string(),
            });
        }
        if self.migratable && self.l2_segment_id.is_none() {
            return Err(ChvError::InvalidArgument {
                field: "network.l2.l2_segment_id".to_string(),
                reason: "a migratable network requires an L2 segment id".to_string(),
            });
        }
        if let Some(mode) = self.dhcp_mode.as_deref() {
            if !matches!(mode, "external" | "chv" | "none") {
                return Err(ChvError::InvalidArgument {
                    field: "network.l2.dhcp_mode".to_string(),
                    reason: "must be external, chv, or none".to_string(),
                });
            }
            // CHV dnsmasq is single-host only. A migratable NIC or a declared
            // shared segment must never be materialized with it (ADR-032 §5).
            if mode == "chv" && (self.migratable || self.l2_segment_id.is_some()) {
                return Err(ChvError::InvalidArgument {
                    field: "network.l2.dhcp_mode".to_string(),
                    reason: "chv DHCP cannot be used with a migratable/shared L2".to_string(),
                });
            }
        }
        if let Some(role) = self.role.as_deref() {
            if !matches!(role, "management" | "migration" | "storage" | "tenant") {
                return Err(ChvError::InvalidArgument {
                    field: "network.l2.role".to_string(),
                    reason: "must be management, migration, storage, or tenant".to_string(),
                });
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNetworkAttachmentRef {
    attachment_id: String,
    network_ref: String,
    mac_address: Option<String>,
    #[serde(default)]
    addressing: Option<NicAddressing>,
    #[serde(default)]
    firewall_policy_json: Option<String>,
    #[serde(default)]
    l2: Option<NetworkAttachmentL2>,
}

impl TryFrom<RawNetworkAttachmentRef> for NetworkAttachmentRef {
    type Error = ChvError;

    fn try_from(raw: RawNetworkAttachmentRef) -> Result<Self, Self::Error> {
        let value = Self {
            attachment_id: raw.attachment_id,
            network_ref: raw.network_ref,
            mac_address: raw
                .mac_address
                .map(|mac| canonical_mac_address(&mac, "network.mac_address"))
                .transpose()?,
            addressing: raw.addressing,
            // An empty (or whitespace) policy is semantically absent —
            // normalize here so the durable definition never carries
            // Some("") sentinel values.
            firewall_policy_json: raw.firewall_policy_json.filter(|p| !p.trim().is_empty()),
            l2: raw.l2.and_then(NetworkAttachmentL2::normalize),
        };
        value.validate()?;
        Ok(value)
    }
}

/// Authoritative execution classification for `MutationCommand::UpdateVm`.
///
/// Derived at Core acceptance from the stored VM definition before the
/// accepted definition overwrites it. `MetadataOnly` proves compute did not
/// change (metadata may have changed or the update may be a complete no-op),
/// so the runtime must converge without touching the VMM or runtime adapter.
/// `ComputeChanged` requires the existing compute-update path. Older journals
/// omit the classification and fall back to that compute path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateVmEffect {
    MetadataOnly,
    ComputeChanged,
    /// #1254: compute is unchanged and only the virtio-balloon target
    /// (`size_bytes`) changed. The runtime executes the live balloon resize
    /// seam, never the compute update path.
    BalloonTargetChanged,
    /// #1256 slice 2: compute, balloon, metadata are unchanged and only the
    /// coherent hugepage policy pair (`memory_hugepages`,
    /// `memory_hugepage_size_bytes`) changed. The runtime converges the
    /// persisted next-boot hypervisor memory policy without touching a live
    /// VMM.
    HugepagePolicyChanged,
}

/// True when `desired` is a complete same-desired VM update: every desired
/// field (compute, balloon, hugepage policy, metadata, platform, attachments)
/// equals `current` apart from the monotonically advanced resource version.
/// #1204 B4.2 uses this to distinguish a genuine same-desired no-op that must
/// not be classified `MetadataOnly` for a reservation-bearing running VM from
/// unrelated balloon/hugepage/metadata edits.
pub fn vm_update_is_complete_same_desired(current: &VmDefinition, desired: &VmDefinition) -> bool {
    let mut normalized = desired.clone();
    normalized.resource_version = current.resource_version;
    normalized == *current
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawVmDefinition")]
pub struct VmDefinition {
    pub id: VmId,
    pub name: String,
    /// Operator-visible display name (rename target). Immutable `name`
    /// remains the legacy runtime identity; absent falls back to `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Optional operator description, bounded and control-character free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Operator labels, bounded path-safe key/value map.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    pub boot: BootSpec,
    pub compute: ComputeSpec,
    pub storage: Vec<StorageAttachmentRef>,
    pub networks: Vec<NetworkAttachmentRef>,
    /// #1213: stopped-VM read-only ISO media attachments (read-only raw disk).
    /// Empty/absent is omitted to keep pre-change JSON byte-identical.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<IsoMediaAttachmentRef>,
    /// #1213: firmware boot-order hint (storage/media attachment ids only).
    /// Empty/absent is omitted to keep pre-change JSON byte-identical.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boot_order: Vec<String>,
    pub requested_power_state: RequestedPowerState,
    pub observed_power_state: ObservedPowerState,
    pub resource_version: ResourceVersion,
    /// Cloud-init userdata for first boot, carried verbatim for the runtime.
    pub cloud_init_userdata: Option<String>,
    /// Hypervisor tuning flags carried verbatim for the runtime (the Core
    /// mirror of the legacy `HypervisorOverrides`). Semantics are enforced
    /// by [`VmDefinition::validate`] via [`HypervisorTuning::validate`] at
    /// every Core boundary (direct submissions, journal replays, and the
    /// legacy-cache migration), mirroring the checks the legacy spec
    /// boundary applies (pinned by a cross-boundary rule-parity test in
    /// chv-agent-core).
    pub hypervisor_tuning: Option<HypervisorTuning>,
    /// G5 vsock monitoring-transport device opt-in, carried verbatim for
    /// the runtime (the Core mirror of the legacy spec's `VsockSpec`).
    /// The node authority owns the addressing (CID, socket path) at
    /// create time — this definition carries only the opt-in. Absent ⇒
    /// no device. Semantics are enforced by [`VmDefinition::validate`]
    /// at every Core boundary, mirroring the legacy spec boundary's
    /// check (pinned by the cross-boundary parity tests).
    pub vsock: Option<VsockDeviceSpec>,
    /// #1250: stable CHV-owned SMBIOS platform identity. Optional so
    /// pre-change journals parse unchanged; existing VMs may transition
    /// `None -> Some` exactly once at dispatch, and once set it is immutable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<PlatformIdentity>,
    /// #1254: optional virtio-balloon config, mirrored verbatim from the
    /// legacy spec. Absent ⇒ no device. Device features are create-time
    /// immutable; only `size_bytes` is mutable after create.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balloon: Option<chv_common::balloon::BalloonConfig>,
}

/// Core mirror of the vsock device opt-in (see [`VmDefinition::vsock`]).
/// Present must be `enabled: true`; the opt-out form is `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VsockDeviceSpec {
    pub enabled: bool,
}

/// Core-owned mirror of the legacy hypervisor override surface. Every field
/// is optional in the legacy sense: absent means "use the runtime's
/// default". Translated 1:1 at the legacy adapter boundary so the durable
/// journal payload stays typed and self-describing (no untyped blobs, no
/// silently dropped legacy fields).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct HypervisorTuning {
    pub cpu_nested: Option<bool>,
    pub cpu_amx: Option<bool>,
    pub cpu_kvm_hyperv: Option<bool>,
    pub memory_mergeable: Option<bool>,
    pub memory_hugepages: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_hugepage_size_bytes: Option<u64>,
    pub memory_shared: Option<bool>,
    pub memory_prefault: Option<bool>,
    pub iommu: Option<bool>,
    pub rng_src: Option<String>,
    pub watchdog: Option<bool>,
    pub landlock_enable: Option<bool>,
    pub serial_mode: Option<String>,
    pub console_mode: Option<String>,
    pub pvpanic: Option<bool>,
    pub tpm_type: Option<String>,
    pub tpm_socket_path: Option<String>,
}

impl HypervisorTuning {
    /// Every field of the tuning surface, in declaration order. Callers at
    /// legacy boundaries use it to distinguish "a field Core does not model"
    /// (unsupported, fail closed) from malformed values, without duplicating
    /// the field list. Pinned by
    /// `hypervisor_tuning_known_fields_match_serialization`: adding a field
    /// without extending this list fails that test.
    pub const KNOWN_FIELDS: &'static [&'static str] = &[
        "cpu_nested",
        "cpu_amx",
        "cpu_kvm_hyperv",
        "memory_mergeable",
        "memory_hugepages",
        "memory_hugepage_size_bytes",
        "memory_shared",
        "memory_prefault",
        "iommu",
        "rng_src",
        "watchdog",
        "landlock_enable",
        "serial_mode",
        "console_mode",
        "pvpanic",
        "tpm_type",
        "tpm_socket_path",
    ];

    /// Semantic rules for the tuning surface, mirroring the checks the
    /// legacy spec boundary (`chv-common`'s validators, applied by
    /// `chv-agent-core`'s `VmSpec::validate`) applies to
    /// `HypervisorOverrides`: `rng_src` must be a non-empty absolute path,
    /// `serial_mode`/`console_mode`/`tpm_type` must be cloud-hypervisor
    /// values, and `tpm_socket_path` requires `tpm_type`. chv-agent-core
    /// pins the two rule sets together (it can see both crates; this crate
    /// must stay independent of the legacy surface).
    pub fn validate(&self) -> Result<(), ChvError> {
        const VALID_SERIAL_MODES: &[&str] = &["Socket", "Pty", "File", "Off", "Null"];
        const VALID_CONSOLE_MODES: &[&str] = &["Pty", "File", "Off", "Null"];
        const VALID_TPM_TYPES: &[&str] = &["swtpm"];
        if let Some(rng_src) = &self.rng_src {
            if rng_src.is_empty() {
                return Err(ChvError::InvalidArgument {
                    field: "hypervisor_tuning.rng_src".to_string(),
                    reason: "rng_src must be non-empty".to_string(),
                });
            }
            if !rng_src.starts_with('/') {
                return Err(ChvError::InvalidArgument {
                    field: "hypervisor_tuning.rng_src".to_string(),
                    reason: "rng_src must be an absolute path".to_string(),
                });
            }
        }
        if let Some(mode) = &self.serial_mode {
            if !VALID_SERIAL_MODES.contains(&mode.as_str()) {
                return Err(ChvError::InvalidArgument {
                    field: "hypervisor_tuning.serial_mode".to_string(),
                    reason: format!("serial_mode must be one of {VALID_SERIAL_MODES:?}"),
                });
            }
        }
        if let Some(mode) = &self.console_mode {
            if !VALID_CONSOLE_MODES.contains(&mode.as_str()) {
                return Err(ChvError::InvalidArgument {
                    field: "hypervisor_tuning.console_mode".to_string(),
                    reason: format!("console_mode must be one of {VALID_CONSOLE_MODES:?}"),
                });
            }
        }
        if let Some(tpm_type) = &self.tpm_type {
            if !VALID_TPM_TYPES.contains(&tpm_type.as_str()) {
                return Err(ChvError::InvalidArgument {
                    field: "hypervisor_tuning.tpm_type".to_string(),
                    reason: format!("tpm_type must be one of {VALID_TPM_TYPES:?}"),
                });
            }
        }
        if self.tpm_type.is_none() && self.tpm_socket_path.is_some() {
            return Err(ChvError::InvalidArgument {
                field: "hypervisor_tuning.tpm_socket_path".to_string(),
                reason: "tpm_socket_path cannot be set without tpm_type".to_string(),
            });
        }
        chv_common::hypervisor::validate_hugepage_policy(
            self.memory_hugepages,
            self.memory_hugepage_size_bytes,
            None,
        )
        .map_err(|reason| ChvError::InvalidArgument {
            field: "hypervisor_tuning.memory_hugepage_size_bytes".to_string(),
            reason,
        })?;
        Ok(())
    }

    /// Validate the hugepage memory alignment against a concrete memory size.
    /// The model-level [`Self::validate`] checks only fixed supported size
    /// constants and coherence; this extends the same rule with
    /// `memory_bytes` divisibility at the definition boundary.
    pub fn validate_for_memory(&self, memory_bytes: u64) -> Result<(), ChvError> {
        self.validate()?;
        chv_common::hypervisor::validate_hugepage_policy(
            self.memory_hugepages,
            self.memory_hugepage_size_bytes,
            Some(memory_bytes),
        )
        .map_err(|reason| ChvError::InvalidArgument {
            field: "hypervisor_tuning.memory_hugepage_size_bytes".to_string(),
            reason,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawVmDefinition {
    id: VmId,
    name: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    boot: BootSpec,
    compute: ComputeSpec,
    storage: Vec<StorageAttachmentRef>,
    networks: Vec<NetworkAttachmentRef>,
    #[serde(default)]
    media: Vec<IsoMediaAttachmentRef>,
    #[serde(default)]
    boot_order: Vec<String>,
    requested_power_state: RequestedPowerState,
    observed_power_state: ObservedPowerState,
    resource_version: ResourceVersion,
    #[serde(default)]
    cloud_init_userdata: Option<String>,
    #[serde(default)]
    hypervisor_tuning: Option<HypervisorTuning>,
    #[serde(default)]
    vsock: Option<VsockDeviceSpec>,
    #[serde(default)]
    platform: Option<PlatformIdentity>,
    #[serde(default)]
    balloon: Option<chv_common::balloon::BalloonConfig>,
}

impl TryFrom<RawVmDefinition> for VmDefinition {
    type Error = ChvError;

    fn try_from(raw: RawVmDefinition) -> Result<Self, Self::Error> {
        let value = Self {
            id: raw.id,
            name: raw.name,
            display_name: raw.display_name,
            description: raw.description,
            labels: raw.labels,
            boot: raw.boot,
            compute: raw.compute,
            storage: raw.storage,
            networks: raw.networks,
            media: raw.media,
            boot_order: raw.boot_order,
            requested_power_state: raw.requested_power_state,
            observed_power_state: raw.observed_power_state,
            resource_version: raw.resource_version,
            cloud_init_userdata: raw.cloud_init_userdata,
            hypervisor_tuning: raw.hypervisor_tuning,
            vsock: raw.vsock,
            platform: raw.platform,
            balloon: raw.balloon,
        };
        value.validate()?;
        Ok(value)
    }
}

impl VmDefinition {
    pub fn validate(&self) -> Result<(), ChvError> {
        require_safe_id(self.id.as_str(), "vm.id")?;
        require_non_empty("vm.name", &self.name)?;
        if let Some(display_name) = &self.display_name {
            validate_vm_display_name(display_name)?;
        }
        if let Some(description) = &self.description {
            validate_vm_description(description)?;
        }
        validate_vm_labels(&self.labels)?;
        self.boot.validate()?;
        self.compute.validate()?;
        for attachment in &self.storage {
            attachment.validate()?;
        }
        for attachment in &self.networks {
            attachment.validate()?;
        }
        for attachment in &self.media {
            attachment.validate()?;
        }
        let mut attachment_ids = std::collections::HashSet::new();
        for attachment_id in self
            .storage
            .iter()
            .map(|item| item.attachment_id.as_str())
            .chain(self.networks.iter().map(|item| item.attachment_id.as_str()))
            .chain(self.media.iter().map(|item| item.attachment_id.as_str()))
        {
            if !attachment_ids.insert(attachment_id) {
                return Err(ChvError::InvalidArgument {
                    field: "vm.attachments".to_string(),
                    reason: format!("duplicate attachment_id {attachment_id}"),
                });
            }
        }
        // #1213: boot order is an ordered unique list of safe ids whose
        // targets exist as storage or media attachments in this definition.
        // Network/PXE ids are not eligible and direct-kernel boot has no
        // device-selection order.
        let mut boot_ids = std::collections::HashSet::new();
        for boot_id in &self.boot_order {
            require_safe_id(boot_id, "vm.boot_order")?;
            if !boot_ids.insert(boot_id.as_str()) {
                return Err(ChvError::InvalidArgument {
                    field: "vm.boot_order".to_string(),
                    reason: format!("duplicate boot_order attachment_id {boot_id}"),
                });
            }
        }
        if !self.boot_order.is_empty() {
            if self.boot.mode() == BootMode::DirectKernel {
                return Err(ChvError::InvalidArgument {
                    field: "vm.boot_order".to_string(),
                    reason: "non-empty boot_order is unsupported for direct-kernel boot; boot order requires firmware boot".to_string(),
                });
            }
            let eligible: std::collections::HashSet<&str> = self
                .storage
                .iter()
                .map(|item| item.attachment_id.as_str())
                .chain(self.media.iter().map(|item| item.attachment_id.as_str()))
                .collect();
            for boot_id in &self.boot_order {
                if !eligible.contains(boot_id.as_str()) {
                    return Err(ChvError::InvalidArgument {
                        field: "vm.boot_order".to_string(),
                        reason: format!(
                            "boot_order attachment_id {boot_id} does not reference an existing storage or media attachment"
                        ),
                    });
                }
            }
        }
        let mut mac_addresses = std::collections::HashSet::new();
        let mut network_ip_addresses = std::collections::HashSet::new();
        for attachment in &self.networks {
            if let Some(mac_address) = attachment.mac_address.as_deref() {
                if !mac_addresses.insert(mac_address.to_ascii_lowercase()) {
                    return Err(ChvError::InvalidArgument {
                        field: "vm.networks.mac_address".to_string(),
                        reason: format!(
                            "duplicate MAC address {mac_address} on network attachment {}",
                            attachment.attachment_id
                        ),
                    });
                }
            }
            if let Some(addressing) = attachment.addressing.as_ref() {
                let ip_address = addressing.ip_address.trim();
                if !ip_address.is_empty()
                    && !network_ip_addresses
                        .insert((attachment.network_ref.as_str(), ip_address.to_string()))
                {
                    return Err(ChvError::InvalidArgument {
                        field: "vm.networks.addressing.ip_address".to_string(),
                        reason: format!(
                            "duplicate IP address {ip_address} on network {} for network attachment {}",
                            attachment.network_ref, attachment.attachment_id
                        ),
                    });
                }
            }
        }
        if let Some(tuning) = &self.hypervisor_tuning {
            tuning.validate_for_memory(self.compute.memory_bytes)?;
        }
        if let Some(vsock) = &self.vsock {
            if !vsock.enabled {
                return Err(ChvError::InvalidArgument {
                    field: "vm.vsock.enabled".to_string(),
                    reason: "vm.vsock.enabled cannot be false — omit vsock entirely to \
                             opt out (the device is strictly opt-in)"
                        .to_string(),
                });
            }
        }
        if let Some(platform) = &self.platform {
            platform
                .validate_with_vm_id(self.id.as_str())
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "vm.platform".to_string(),
                    reason,
                })?;
        }
        if let Some(balloon) = &self.balloon {
            balloon
                .validate_for_memory(self.compute.memory_bytes)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "vm.balloon".to_string(),
                    reason,
                })?;
        }
        Ok(())
    }
}

/// Identity an operation is journaled against.
///
/// VM operations carry exactly one [`VmId`]; volume-only snapshot/clone
/// operations carry exactly one [`VolumeId`]. The enum is serialized as the
/// legacy single-field shape (`{"vm_id": ...}` or `{"volume_id": ...}`) so
/// existing VM operation JSON remains byte-compatible.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum OperationSubject {
    Vm(VmId),
    Volume(VolumeId),
}

impl OperationSubject {
    pub fn vm_id(&self) -> Option<&VmId> {
        match self {
            Self::Vm(vm_id) => Some(vm_id),
            Self::Volume(_) => None,
        }
    }

    pub fn volume_id(&self) -> Option<&VolumeId> {
        match self {
            Self::Vm(_) => None,
            Self::Volume(volume_id) => Some(volume_id),
        }
    }

    /// The subject's identity as a stable operator-facing string.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Vm(vm_id) => vm_id.as_str(),
            Self::Volume(volume_id) => volume_id.as_str(),
        }
    }
}

impl fmt::Display for OperationSubject {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl Serialize for OperationSubject {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("OperationSubject", 1)?;
        match self {
            Self::Vm(vm_id) => state.serialize_field("vm_id", vm_id)?,
            Self::Volume(volume_id) => state.serialize_field("volume_id", volume_id)?,
        }
        state.end()
    }
}

impl<'de> Deserialize<'de> for OperationSubject {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawSubject {
            vm_id: Option<VmId>,
            volume_id: Option<VolumeId>,
        }
        let raw = RawSubject::deserialize(deserializer)?;
        match (raw.vm_id, raw.volume_id) {
            (Some(vm_id), None) => Ok(Self::Vm(vm_id)),
            (None, Some(volume_id)) => Ok(Self::Volume(volume_id)),
            (None, None) => Err(serde::de::Error::custom(
                "operation subject requires vm_id or volume_id",
            )),
            (Some(_), Some(_)) => Err(serde::de::Error::custom(
                "operation subject cannot carry both vm_id and volume_id",
            )),
        }
    }
}

/// Restart classification for an incomplete operation.
///
/// The policy is deliberately split from execution: E04 PR1 defines it but
/// enables no snapshot/clone execution. `OPERATION_IN_DOUBT` is never retried
/// blindly; the resume arm is best-effort and still ends in inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationRestartPolicy {
    /// Accepted operations are safe to (re)schedule.
    Ready,
    /// Claimed by the live process; not a restart candidate.
    InFlight,
    /// Durable restart marker present: surface for inspection, never retry.
    InspectRequired,
    /// A VM snapshot had durably paused the VM before the crash. Best-effort
    /// resume, then inspection — never re-run the snapshot copy.
    ResumePausedVmSnapshotThenInspect,
    /// Already terminal.
    Terminal,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawOperation")]
pub struct Operation {
    pub id: OperationId,
    pub kind: OperationKind,
    pub subject: OperationSubject,
    pub status: OperationStatus,
    pub request_fingerprint: String,
    pub attempt_count: u32,
    pub max_attempts: u32,
}

impl Operation {
    pub fn vm_id(&self) -> Option<&VmId> {
        self.subject.vm_id()
    }

    pub fn volume_id(&self) -> Option<&VolumeId> {
        self.subject.volume_id()
    }

    /// Fail closed for callers that require a VM subject.
    pub fn require_vm_id(&self) -> Result<&VmId, ChvError> {
        self.subject
            .vm_id()
            .ok_or_else(|| ChvError::InvalidArgument {
                field: "operation.subject".to_string(),
                reason: format!(
                    "operation {} kind {:?} requires a VM subject",
                    self.id, self.kind
                ),
            })
    }

    pub fn validate(&self) -> Result<(), ChvError> {
        require_non_empty("operation.request_fingerprint", &self.request_fingerprint)?;
        if self.max_attempts == 0 {
            return Err(ChvError::InvalidArgument {
                field: "operation.max_attempts".to_string(),
                reason: "must be greater than zero".to_string(),
            });
        }
        if self.attempt_count > self.max_attempts {
            return Err(ChvError::InvalidArgument {
                field: "operation.attempt_count".to_string(),
                reason: "must not exceed max_attempts".to_string(),
            });
        }
        let subject_matches = if self.kind.is_volume_subject() {
            matches!(self.subject, OperationSubject::Volume(_))
        } else {
            matches!(self.subject, OperationSubject::Vm(_))
        };
        if !subject_matches {
            return Err(ChvError::InvalidArgument {
                field: "operation.subject".to_string(),
                reason: format!(
                    "subject class disagrees with operation kind {:?}",
                    self.kind
                ),
            });
        }
        Ok(())
    }

    /// Restart policy for this operation (see [`OperationRestartPolicy`]).
    ///
    /// `restart_interrupted` is the durable restart marker written once at
    /// process start. `vm_snapshot_paused_marker` is the durable marker a
    /// future Executor writes when a VM snapshot paused the guest; it is
    /// accepted only for a `SnapshotVm` operation.
    pub fn restart_policy(
        &self,
        restart_interrupted: bool,
        vm_snapshot_paused_marker: bool,
    ) -> OperationRestartPolicy {
        match self.status {
            OperationStatus::Accepted => OperationRestartPolicy::Ready,
            OperationStatus::Running if !restart_interrupted => OperationRestartPolicy::InFlight,
            OperationStatus::Running
                if self.kind == OperationKind::SnapshotVm && vm_snapshot_paused_marker =>
            {
                OperationRestartPolicy::ResumePausedVmSnapshotThenInspect
            }
            OperationStatus::Running => OperationRestartPolicy::InspectRequired,
            OperationStatus::Succeeded | OperationStatus::Failed | OperationStatus::Unsupported => {
                OperationRestartPolicy::Terminal
            }
        }
    }
}

impl serde::Serialize for Operation {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("Operation", 7)?;
        state.serialize_field("id", &self.id)?;
        state.serialize_field("kind", &self.kind)?;
        match &self.subject {
            OperationSubject::Vm(vm_id) => state.serialize_field("vm_id", vm_id)?,
            OperationSubject::Volume(volume_id) => state.serialize_field("volume_id", volume_id)?,
        }
        state.serialize_field("status", &self.status)?;
        state.serialize_field("request_fingerprint", &self.request_fingerprint)?;
        state.serialize_field("attempt_count", &self.attempt_count)?;
        state.serialize_field("max_attempts", &self.max_attempts)?;
        state.end()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOperation {
    id: OperationId,
    kind: OperationKind,
    #[serde(default)]
    vm_id: Option<VmId>,
    #[serde(default)]
    volume_id: Option<VolumeId>,
    status: OperationStatus,
    request_fingerprint: String,
    attempt_count: u32,
    max_attempts: u32,
}

impl TryFrom<RawOperation> for Operation {
    type Error = ChvError;

    fn try_from(raw: RawOperation) -> Result<Self, Self::Error> {
        let subject = match (raw.vm_id, raw.volume_id) {
            (Some(vm_id), None) => OperationSubject::Vm(vm_id),
            (None, Some(volume_id)) => OperationSubject::Volume(volume_id),
            (None, None) => {
                return Err(ChvError::InvalidArgument {
                    field: "operation.subject".to_string(),
                    reason: "must carry vm_id or volume_id".to_string(),
                })
            }
            (Some(_), Some(_)) => {
                return Err(ChvError::InvalidArgument {
                    field: "operation.subject".to_string(),
                    reason: "cannot carry both vm_id and volume_id".to_string(),
                })
            }
        };
        let value = Self {
            id: raw.id,
            kind: raw.kind,
            subject,
            status: raw.status,
            request_fingerprint: raw.request_fingerprint,
            attempt_count: raw.attempt_count,
            max_attempts: raw.max_attempts,
        };
        value.validate()?;
        Ok(value)
    }
}

/// Canonical fingerprint for a volume snapshot request (E04).
///
/// Binds the source volume identity, the snapshot name, and the source
/// generation so a retry with a superseded generation or a different name can
/// never replay an accepted operation.
pub fn snapshot_volume_fingerprint(
    source_volume_id: &VolumeId,
    snapshot_name: &str,
    source_generation: ResourceVersion,
) -> Result<String, serde_json::Error> {
    canonical_request_fingerprint(&serde_json::json!({
        "operation": "snapshot_volume",
        "source_volume_id": source_volume_id,
        "snapshot_name": snapshot_name,
        "source_generation": source_generation,
    }))
}

/// Canonical fingerprint for a volume clone request (E04).
///
/// Binds BOTH volume identities (source and target), the snapshot name, and
/// the source generation.
pub fn clone_volume_fingerprint(
    source_volume_id: &VolumeId,
    target_volume_id: &VolumeId,
    snapshot_name: &str,
    source_generation: ResourceVersion,
) -> Result<String, serde_json::Error> {
    canonical_request_fingerprint(&serde_json::json!({
        "operation": "clone_volume",
        "source_volume_id": source_volume_id,
        "target_volume_id": target_volume_id,
        "snapshot_name": snapshot_name,
        "source_generation": source_generation,
    }))
}

/// Canonical fingerprint for a VM snapshot request (E04).
pub fn snapshot_vm_fingerprint(
    vm_id: &VmId,
    snapshot_name: &str,
    source_generation: ResourceVersion,
) -> Result<String, serde_json::Error> {
    canonical_request_fingerprint(&serde_json::json!({
        "operation": "snapshot_vm",
        "vm_id": vm_id,
        "snapshot_name": snapshot_name,
        "source_generation": source_generation,
    }))
}

/// Prefix of operation IDs constructed by the legacy control-plane adapter.
///
/// Shared by the write paths (which reject `legacy:` submissions that lack a
/// legacy generation) and the store's reopen validation (which treats rows with
/// this prefix as legacy-provenance when they carry metadata).
pub const LEGACY_OPERATION_ID_PREFIX: &str = "legacy:";

/// Durable audit metadata recorded alongside an accepted operation.
///
/// Native submits journal the local surface as the requester; legacy submits
/// journal the control-plane caller, its external operation ID, the request
/// timestamp, and the legacy desired generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationRequestMetadata {
    pub requested_by: String,
    pub external_operation_id: String,
    pub request_unix_ms: i64,
    pub legacy_generation: Option<u64>,
}

/// Maximum supported `OperationRequestMetadata::request_unix_ms`.
///
/// Equal to 9999-12-31T23:59:59.999Z, the largest `SystemTime` representable
/// in milliseconds on most runtimes, so any in-range value maps to a valid
/// timestamp rather than an overflow-resolved instant.
pub const MAX_REQUEST_UNIX_MS: i64 = 253_402_300_799_999;

impl OperationRequestMetadata {
    pub fn validate(&self) -> Result<(), String> {
        if self.requested_by.trim().is_empty() {
            return Err("operation.request_metadata.requested_by must not be empty".to_owned());
        }
        if self.requested_by.chars().count() > 1024 {
            return Err(
                "operation.request_metadata.requested_by must be at most 1024 characters"
                    .to_owned(),
            );
        }
        if self.external_operation_id.trim().is_empty() {
            return Err(
                "operation.request_metadata.external_operation_id must not be empty".to_owned(),
            );
        }
        if self.external_operation_id.chars().count() > 1024 {
            return Err(
                "operation.request_metadata.external_operation_id must be at most 1024 characters"
                    .to_owned(),
            );
        }
        if self.request_unix_ms <= 0 {
            return Err(
                "operation.request_metadata.request_unix_ms must be greater than zero".to_owned(),
            );
        }
        if self.request_unix_ms > MAX_REQUEST_UNIX_MS {
            return Err(
                "operation.request_metadata.request_unix_ms exceeds the maximum supported timestamp"
                    .to_owned(),
            );
        }
        if let Some(generation) = self.legacy_generation {
            if generation < 1 {
                return Err(
                    "operation.request_metadata.legacy_generation must be at least 1".to_owned(),
                );
            }
            if generation > i64::MAX as u64 {
                return Err(
                    "operation.request_metadata.legacy_generation exceeds SQLite storage range"
                        .to_owned(),
                );
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawOperationStep")]
pub struct OperationStep {
    pub operation_id: OperationId,
    pub index: u32,
    pub name: String,
    pub status: StepStatus,
    pub attempt_count: u32,
    pub last_error: Option<String>,
}

impl OperationStep {
    pub fn validate(&self) -> Result<(), ChvError> {
        require_non_empty("operation_step.name", &self.name)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOperationStep {
    operation_id: OperationId,
    index: u32,
    name: String,
    status: StepStatus,
    attempt_count: u32,
    last_error: Option<String>,
}

impl TryFrom<RawOperationStep> for OperationStep {
    type Error = ChvError;

    fn try_from(raw: RawOperationStep) -> Result<Self, Self::Error> {
        let value = Self {
            operation_id: raw.operation_id,
            index: raw.index,
            name: raw.name,
            status: raw.status,
            attempt_count: raw.attempt_count,
            last_error: raw.last_error,
        };
        value.validate()?;
        Ok(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawOperationEvent")]
pub struct OperationEvent {
    pub id: EventId,
    pub sequence: u64,
    pub operation_id: Option<OperationId>,
    pub vm_id: Option<VmId>,
    pub kind: String,
    pub payload: serde_json::Value,
}

impl OperationEvent {
    pub fn validate(&self) -> Result<(), ChvError> {
        if self.sequence == 0 {
            return Err(ChvError::InvalidArgument {
                field: "event.sequence".to_string(),
                reason: "must be greater than zero".to_string(),
            });
        }
        require_non_empty("event.kind", &self.kind)?;
        if self.kind.starts_with(LIVE_COMPUTE_EVENT_PREFIX) {
            let _ = LiveComputeEvent::parse(&self.kind, &self.payload)?;
            if self.operation_id.is_none() || self.vm_id.is_none() {
                return Err(ChvError::InvalidArgument {
                    field: "event.live_compute".to_string(),
                    reason: "live compute events must be operation- and VM-scoped".to_string(),
                });
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOperationEvent {
    id: EventId,
    sequence: u64,
    operation_id: Option<OperationId>,
    vm_id: Option<VmId>,
    kind: String,
    payload: serde_json::Value,
}

impl TryFrom<RawOperationEvent> for OperationEvent {
    type Error = ChvError;

    fn try_from(raw: RawOperationEvent) -> Result<Self, Self::Error> {
        let value = Self {
            id: raw.id,
            sequence: raw.sequence,
            operation_id: raw.operation_id,
            vm_id: raw.vm_id,
            kind: raw.kind,
            payload: raw.payload,
        };
        value.validate()?;
        Ok(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawOwnershipMarker")]
pub struct OwnershipMarker {
    pub vm_id: VmId,
    pub owner_id: HostId,
    pub ownership: OwnershipClass,
    pub recovery: RecoveryClass,
    pub marker_version: u32,
}

impl OwnershipMarker {
    pub fn validate(&self) -> Result<(), ChvError> {
        if self.marker_version == 0 {
            return Err(ChvError::InvalidArgument {
                field: "ownership.marker_version".to_string(),
                reason: "must be greater than zero".to_string(),
            });
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOwnershipMarker {
    vm_id: VmId,
    owner_id: HostId,
    ownership: OwnershipClass,
    recovery: RecoveryClass,
    marker_version: u32,
}

impl TryFrom<RawOwnershipMarker> for OwnershipMarker {
    type Error = ChvError;

    fn try_from(raw: RawOwnershipMarker) -> Result<Self, Self::Error> {
        let value = Self {
            vm_id: raw.vm_id,
            owner_id: raw.owner_id,
            ownership: raw.ownership,
            recovery: raw.recovery,
            marker_version: raw.marker_version,
        };
        value.validate()?;
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_reject_empty_and_whitespace_values() {
        assert!(VmId::new("").is_err());
        assert!(HostId::new("  ").is_err());
        assert!(serde_json::from_str::<OperationId>(r#""""#).is_err());
    }

    #[test]
    fn resource_versions_start_at_one_and_increment_safely() {
        assert!(ResourceVersion::new(0).is_err());
        assert!(serde_json::from_str::<ResourceVersion>("0").is_err());
        let version = ResourceVersion::ONE;
        assert_eq!(version.next().unwrap().get(), 2);
        assert!(ResourceVersion::new(u64::MAX).unwrap().next().is_err());
    }

    #[test]
    fn compute_and_boot_validation_reject_unusable_values() {
        assert!(ComputeSpec::new(0, 1024).is_err());
        assert!(ComputeSpec::new(1, 0).is_err());
        assert!(BootSpec::new(" ").is_err());
    }

    #[test]
    fn capabilities_default_to_false() {
        let capabilities = HostCapabilities::default();
        assert!(!capabilities.vm_definitions);
        assert!(!capabilities.power_start);
        assert!(!capabilities.power_stop);
        assert!(!capabilities.power_reboot);
        assert!(!capabilities.live_update_vcpus);
        assert!(!capabilities.live_update_memory);
        assert!(!capabilities.event_watch);
    }

    #[test]
    fn domain_contract_rejects_cloud_and_unknown_fields() {
        let input = r#"{
            "id":"vm-1",
            "name":"test",
            "boot":{"kernel":"kernel-ref","firmware":null,"initial_disk":null},
            "compute":{"vcpus":2,"memory_bytes":1073741824},
            "storage":[],
            "networks":[],
            "requested_power_state":"stopped",
            "observed_power_state":"unknown",
            "resource_version":1,
            "project_id":"must-not-enter-core"
        }"#;
        assert!(serde_json::from_str::<VmDefinition>(input).is_err());
    }

    #[test]
    fn vm_definition_round_trips() {
        let definition = VmDefinition {
            balloon: None,
            id: VmId::new("vm-1").unwrap(),

            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: "test".to_string(),
            boot: BootSpec::new("kernel-ref").unwrap(),
            compute: ComputeSpec::new(2, 1_073_741_824).unwrap(),
            storage: vec![StorageAttachmentRef {
                attachment_id: "disk-0".to_string(),
                storage_ref: "volume-1".to_string(),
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
            }],
            networks: vec![],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        };
        let encoded = serde_json::to_string(&definition).unwrap();
        let decoded: VmDefinition = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, definition);
    }

    #[test]
    fn storage_attachment_backend_class_is_serde_additive_under_deny_unknown_fields() {
        // #379 PR 2 pin (A7, the §7 serde caveat): the class field must
        // be additive on the ONE serde surface where that is not
        // automatic — StorageAttachmentRef carries
        // `deny_unknown_fields` + `try_from`, so (i) a pre-#379
        // attachment JSON (no backend_class key) must still
        // deserialize, (ii) one carrying the field must deserialize to
        // the same value, and (iii) serializing a None-class attachment
        // must OMIT the key (the absent-field = default contract, so
        // re-serialized definitions stay byte-shaped like pre-#379
        // ones).
        let pre = r#"{
            "attachment_id": "disk-0",
            "storage_ref": "volume-1",
            "read_only": false
        }"#;
        let decoded: StorageAttachmentRef = serde_json::from_str(pre).unwrap();
        assert_eq!(decoded.backend_class, None);

        let with_class: StorageAttachmentRef = serde_json::from_str(
            r#"{
                "attachment_id": "disk-0",
                "storage_ref": "volume-1",
                "read_only": false,
                "backend_class": "lvm"
            }"#,
        )
        .unwrap();
        assert_eq!(with_class.backend_class.as_deref(), Some("lvm"));

        // Round trip: the carried class survives, and a None class
        // serializes WITHOUT the key.
        let encoded = serde_json::to_string(&with_class).unwrap();
        let reparsed: StorageAttachmentRef = serde_json::from_str(&encoded).unwrap();
        assert_eq!(reparsed, with_class);

        let none_class = StorageAttachmentRef {
            attachment_id: "disk-0".to_string(),
            storage_ref: "volume-1".to_string(),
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
        let encoded = serde_json::to_string(&none_class).unwrap();
        assert!(
            !encoded.contains("backend_class"),
            "a None class must omit the key, got: {encoded}"
        );
        let reparsed: StorageAttachmentRef = serde_json::from_str(&encoded).unwrap();
        assert_eq!(reparsed, none_class);

        // An empty-string class is a malformed value, not a silent
        // default — the same treatment seed_from gets.
        let empty_class = r#"{
            "attachment_id": "disk-0",
            "storage_ref": "volume-1",
            "read_only": false,
            "backend_class": ""
        }"#;
        assert!(serde_json::from_str::<StorageAttachmentRef>(empty_class).is_err());
    }

    #[test]
    fn migration_definition_validation_refuses_invalid_disk_qos() {
        let definition = VmDefinition {
            balloon: None,
            id: VmId::new("vm-qos-invalid").unwrap(),
            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: "qos-invalid".to_string(),
            boot: BootSpec::new("kernel-ref").unwrap(),
            compute: ComputeSpec::new(1, 512 * 1024 * 1024).unwrap(),
            storage: vec![StorageAttachmentRef {
                attachment_id: "disk-0".to_string(),
                storage_ref: "volume-1".to_string(),
                read_only: false,
                size_bytes: Some(1024),
                seed_from: None,
                backend_class: Some("nfs".to_string()),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: None,
                migratable: None,
                direct: None,
                locator: None,
                qos: Some(chv_common::disk_qos::DiskQos {
                    max_bytes_burst: Some(1024),
                    ..Default::default()
                }),
            }],
            networks: vec![],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        };
        let error = validate_migration_definition(&definition, "local").unwrap_err();
        assert!(
            matches!(&error, ChvError::InvalidArgument { field, reason }
                if field == "storage.qos" && reason.contains("max_bytes_burst requires max_bytes_per_sec")),
            "invalid QoS must fail migration validation closed: {error:?}"
        );
    }

    #[test]
    fn storage_attachment_disk_qos_is_serde_additive_and_validated() {
        let pre = r#"{
            "attachment_id": "disk-0",
            "storage_ref": "volume-1",
            "read_only": false
        }"#;
        let decoded: StorageAttachmentRef = serde_json::from_str(pre).unwrap();
        assert_eq!(decoded.qos, None);
        let encoded = serde_json::to_string(&decoded).unwrap();
        assert!(!encoded.contains("qos"), "{encoded}");

        let with_qos: StorageAttachmentRef = serde_json::from_str(
            r#"{
                "attachment_id": "disk-0",
                "storage_ref": "volume-1",
                "read_only": false,
                "qos": {
                    "max_bytes_per_sec": 1048576,
                    "max_iops": 500,
                    "max_bytes_burst": 2097152,
                    "max_iops_burst": 100
                }
            }"#,
        )
        .unwrap();
        let qos = with_qos.qos.expect("qos parsed");
        assert_eq!(qos.max_bytes_per_sec, Some(1_048_576));
        assert_eq!(qos.max_iops, Some(500));
        assert_eq!(qos.max_bytes_burst, Some(2_097_152));
        assert_eq!(qos.max_iops_burst, Some(100));
        let encoded = serde_json::to_string(&with_qos).unwrap();
        assert_eq!(
            serde_json::from_str::<StorageAttachmentRef>(&encoded).unwrap(),
            with_qos
        );

        // An all-absent object normalizes to None and serializes without the key.
        let empty: StorageAttachmentRef = serde_json::from_str(
            r#"{
                "attachment_id": "disk-0",
                "storage_ref": "volume-1",
                "read_only": false,
                "qos": {}
            }"#,
        )
        .unwrap();
        assert_eq!(empty.qos, None);
        assert!(!serde_json::to_string(&empty).unwrap().contains("qos"));

        // Unknown keys, non-positive values, and orphan bursts are refused.
        for bad in [
            r#"{"max_iops": 1, "bogus": true}"#,
            r#"{"max_bytes_per_sec": 0}"#,
            r#"{"max_iops": -1}"#,
            r#"{"max_bytes_burst": 1024}"#,
            r#"{"max_iops_burst": 10}"#,
        ] {
            let json = format!(
                r#"{{"attachment_id":"disk-0","storage_ref":"volume-1","read_only":false,"qos":{bad}}}"#
            );
            assert!(
                serde_json::from_str::<StorageAttachmentRef>(&json).is_err(),
                "invalid qos must be refused: {bad}"
            );
        }
    }

    #[test]
    fn storage_attachment_nfs_identity_and_direct_are_serde_additive() {
        // E07 journal compatibility: a Core definition written before the
        // `nfs` identity existed must still deserialize (the `try_from`
        // path goes through `RawStorageAttachmentRef` under
        // `deny_unknown_fields`), and must yield no identity.
        let pre = r#"{
            "attachment_id": "disk-0",
            "storage_ref": "volume-1",
            "read_only": false,
            "size_bytes": 10737418240,
            "backend_class": "nfs"
        }"#;
        let decoded: StorageAttachmentRef = serde_json::from_str(pre).unwrap();
        assert_eq!(decoded.nfs_mount_path, None);
        assert_eq!(decoded.nfs_fsid, None);
        assert_eq!(decoded.image_type, None);
        assert_eq!(decoded.migratable, None);
        assert_eq!(decoded.direct, None);

        // A definition carrying the full identity + O_DIRECT intent
        // round-trips through the raw struct with every value intact.
        let with_identity = r#"{
            "attachment_id": "disk-0",
            "storage_ref": "volume-1",
            "read_only": false,
            "backend_class": "nfs",
            "nfs_mount_path": "/mnt/chv-shared",
            "nfs_fsid": "0x5f3a1c2b0000000a",
            "image_type": "raw",
            "migratable": true,
            "direct": true
        }"#;
        let decoded: StorageAttachmentRef = serde_json::from_str(with_identity).unwrap();
        assert_eq!(decoded.nfs_mount_path.as_deref(), Some("/mnt/chv-shared"));
        assert_eq!(decoded.nfs_fsid.as_deref(), Some("0x5f3a1c2b0000000a"));
        assert_eq!(decoded.image_type.as_deref(), Some("raw"));
        assert_eq!(decoded.migratable, Some(true));
        assert_eq!(decoded.direct, Some(true));

        let encoded = serde_json::to_string(&decoded).unwrap();
        let reparsed: StorageAttachmentRef = serde_json::from_str(&encoded).unwrap();
        assert_eq!(reparsed, decoded);

        // Absent identity/intent omits every key, so a re-serialized
        // pre-E07 definition stays byte-shaped like the original.
        let none = StorageAttachmentRef {
            attachment_id: "disk-0".to_string(),
            storage_ref: "volume-1".to_string(),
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
        let encoded = serde_json::to_string(&none).unwrap();
        for key in [
            "nfs_mount_path",
            "nfs_fsid",
            "image_type",
            "migratable",
            "direct",
        ] {
            assert!(
                !encoded.contains(key),
                "a None {key} must omit the key, got: {encoded}"
            );
        }

        // A partial export identity is a malformed definition, not a
        // silent half-open: the identity triple travels together.
        let partial = r#"{
            "attachment_id": "disk-0",
            "storage_ref": "volume-1",
            "read_only": false,
            "backend_class": "nfs",
            "nfs_mount_path": "/mnt/chv-shared"
        }"#;
        assert!(serde_json::from_str::<StorageAttachmentRef>(partial).is_err());
        // Empty identity strings are malformed too.
        let empty_fsid = r#"{
            "attachment_id": "disk-0",
            "storage_ref": "volume-1",
            "read_only": false,
            "backend_class": "nfs",
            "nfs_mount_path": "/mnt/chv-shared",
            "nfs_fsid": "",
            "image_type": "raw",
            "migratable": false
        }"#;
        assert!(serde_json::from_str::<StorageAttachmentRef>(empty_fsid).is_err());

        // #984: `image_type` is also the generic declaration for a non-`nfs`
        // class, so it may travel alone and must round-trip. The export
        // identity triple (mount path, fsid, migratable) stays
        // all-or-nothing.
        let generic = r#"{
            "attachment_id": "disk-0",
            "storage_ref": "volume-1",
            "read_only": false,
            "backend_class": "local",
            "image_type": "qcow2"
        }"#;
        let decoded: StorageAttachmentRef = serde_json::from_str(generic).unwrap();
        assert_eq!(decoded.image_type.as_deref(), Some("qcow2"));
        assert_eq!(decoded.nfs_mount_path, None);
        assert_eq!(decoded.nfs_fsid, None);
        assert_eq!(decoded.migratable, None);
        let encoded = serde_json::to_string(&decoded).unwrap();
        assert_eq!(
            serde_json::from_str::<StorageAttachmentRef>(&encoded).unwrap(),
            decoded
        );

        let partial_triple = r#"{
            "attachment_id": "disk-0",
            "storage_ref": "volume-1",
            "read_only": false,
            "backend_class": "nfs",
            "image_type": "raw",
            "nfs_fsid": "0x5f3a1c2b0000000a"
        }"#;
        assert!(serde_json::from_str::<StorageAttachmentRef>(partial_triple).is_err());
    }

    #[test]
    fn vm_definition_round_trips_provisioning_and_tuning_fields() {
        // Journals written before these fields existed deserialize with them
        // absent (covered by the fixtures above); this pins the carried
        // shape: sizing/seed and the #379 storage class on the attachment,
        // addressing on the NIC, and userdata/tuning on the definition all
        // survive a round trip.
        let definition = VmDefinition {
            balloon: None,
            id: VmId::new("vm-1").unwrap(),

            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: "test".to_string(),
            boot: BootSpec::new("kernel-ref").unwrap(),
            compute: ComputeSpec::new(2, 1_073_741_824).unwrap(),
            storage: vec![StorageAttachmentRef {
                attachment_id: "disk-0".to_string(),
                storage_ref: "volume-1".to_string(),
                read_only: false,
                size_bytes: Some(10_737_418_240),
                seed_from: Some("/var/lib/chv/images/ubuntu.img".to_string()),
                backend_class: Some("lvm".to_string()),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: None,
                migratable: None,
                direct: None,
                locator: None,
                qos: None,
            }],
            networks: vec![NetworkAttachmentRef {
                attachment_id: "nic-0".to_string(),
                network_ref: "network-1".to_string(),
                mac_address: None,
                addressing: Some(NicAddressing {
                    ip_address: "10.200.0.47".to_string(),
                    cidr: "10.200.0.0/24".to_string(),
                    gateway: "10.200.0.1".to_string(),
                }),
                firewall_policy_json: None,
                l2: None,
            }],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: Some("#cloud-config".to_string()),
            hypervisor_tuning: Some(HypervisorTuning {
                cpu_nested: Some(true),
                rng_src: Some("/dev/hwrng".to_string()),
                ..Default::default()
            }),
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        };
        let encoded = serde_json::to_string(&definition).unwrap();
        let decoded: VmDefinition = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, definition);
        // Invalid values fail validation, not just serialization.
        let mut zero_sized = definition.clone();
        zero_sized.storage[0].size_bytes = Some(0);
        assert!(zero_sized.validate().is_err());
        let mut empty_ip = definition.clone();
        empty_ip.networks[0].addressing = Some(NicAddressing {
            ip_address: String::new(),
            cidr: "10.200.0.0/24".to_string(),
            gateway: "10.200.0.1".to_string(),
        });
        assert!(empty_ip.validate().is_err());
    }

    #[test]
    fn vm_definition_vsock_is_additive_and_validated() {
        // G5 pin: the vsock opt-in is additive on the
        // deny_unknown_fields + try_from surface — (i) a pre-G5
        // definition JSON (no vsock key) deserializes with vsock: None,
        // (ii) one carrying the field parses to the same value and
        // survives a round trip, (iii) a None opt-in serializes WITHOUT
        // the key (journals stay byte-shaped like pre-G5 ones), and
        // (iv) the enabled:false double negative is rejected at the
        // Core boundary (defense in depth: the legacy spec boundary
        // rejects it first).
        let pre = r#"{
            "id": "vm-1",
            "name": "test",
            "boot": { "kernel": "kernel-ref" },
            "compute": { "vcpus": 2, "memory_bytes": 1073741824 },
            "storage": [],
            "networks": [],
            "requested_power_state": "stopped",
            "observed_power_state": "unknown",
            "resource_version": 1
        }"#;
        let decoded: VmDefinition = serde_json::from_str(pre).unwrap();
        assert_eq!(decoded.vsock, None);
        assert!(decoded.validate().is_ok());

        let with = r#"{
            "id": "vm-1",
            "name": "test",
            "boot": { "kernel": "kernel-ref" },
            "compute": { "vcpus": 2, "memory_bytes": 1073741824 },
            "storage": [],
            "networks": [],
            "requested_power_state": "stopped",
            "observed_power_state": "unknown",
            "resource_version": 1,
            "vsock": { "enabled": true }
        }"#;
        let decoded: VmDefinition = serde_json::from_str(with).unwrap();
        assert_eq!(decoded.vsock, Some(VsockDeviceSpec { enabled: true }));
        assert!(decoded.validate().is_ok());
        // Round trip keeps the opt-in; a None opt-in serializes as null —
        // exactly the shape the sibling optional fields
        // (cloud_init_userdata, hypervisor_tuning) already use, so
        // re-serialized definitions stay consistent with pre-G5 journals.
        let encoded = serde_json::to_string(&decoded).unwrap();
        let reparsed: VmDefinition = serde_json::from_str(&encoded).unwrap();
        assert_eq!(reparsed, decoded);
        let none_encoded = serde_json::to_string(&VmDefinition {
            balloon: None,
            vsock: None,
            ..decoded.clone()
        })
        .unwrap();
        let none_reparsed: VmDefinition = serde_json::from_str(&none_encoded).unwrap();
        assert_eq!(none_reparsed.vsock, None);

        // The double negative is rejected at validation.
        let mut disabled = decoded.clone();
        disabled.vsock = Some(VsockDeviceSpec { enabled: false });
        let err = disabled.validate().unwrap_err();
        assert!(
            matches!(&err, ChvError::InvalidArgument { field, .. } if field == "vm.vsock.enabled"),
            "got {err:?}"
        );
        // And it cannot even enter through the serde boundary's
        // validate-on-try_from path.
        let disabled_json = r#"{
            "id": "vm-1",
            "name": "test",
            "boot": { "kernel": "kernel-ref" },
            "compute": { "vcpus": 2, "memory_bytes": 1073741824 },
            "storage": [],
            "networks": [],
            "requested_power_state": "stopped",
            "observed_power_state": "unknown",
            "resource_version": 1,
            "vsock": { "enabled": false }
        }"#;
        assert!(serde_json::from_str::<VmDefinition>(disabled_json).is_err());
    }

    #[test]
    fn hypervisor_tuning_known_fields_match_serialization() {
        // KNOWN_FIELDS is the classification surface legacy boundaries use to
        // tell "unsupported field" from "malformed value"; it must track the
        // struct exactly, in order.
        let tuning = HypervisorTuning {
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
        let value = serde_json::to_value(&tuning).unwrap();
        let keys: std::collections::BTreeSet<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        // serde_json objects are key-sorted (BTreeMap); compare as sets. The
        // pin is set equality — a field added to the struct (or to the list
        // alone) breaks it.
        assert_eq!(
            keys,
            HypervisorTuning::KNOWN_FIELDS.iter().copied().collect()
        );
    }

    #[test]
    fn hypervisor_tuning_validation_rejects_invalid_semantics() {
        // A fully valid tuning passes.
        let valid = HypervisorTuning {
            rng_src: Some("/dev/hwrng".to_string()),
            serial_mode: Some("Null".to_string()),
            console_mode: Some("Pty".to_string()),
            tpm_type: Some("swtpm".to_string()),
            tpm_socket_path: Some("/run/tpm.sock".to_string()),
            ..Default::default()
        };
        assert!(valid.validate().is_ok());
        assert!(HypervisorTuning::default().validate().is_ok());
        // The Socket serial transport — the agent's default console
        // transport on cloud-hypervisor v43 — is an accepted value.
        assert!(HypervisorTuning {
            serial_mode: Some("Socket".to_string()),
            ..Default::default()
        }
        .validate()
        .is_ok());
        // Each rule rejects exactly its own violation.
        for (tuning, field) in [
            (
                HypervisorTuning {
                    rng_src: Some(String::new()),
                    ..Default::default()
                },
                "rng_src",
            ),
            (
                HypervisorTuning {
                    rng_src: Some("relative/path".to_string()),
                    ..Default::default()
                },
                "rng_src",
            ),
            (
                HypervisorTuning {
                    serial_mode: Some("Hero".to_string()),
                    ..Default::default()
                },
                "serial_mode",
            ),
            (
                HypervisorTuning {
                    console_mode: Some("Hero".to_string()),
                    ..Default::default()
                },
                "console_mode",
            ),
            (
                HypervisorTuning {
                    tpm_type: Some("tpm2".to_string()),
                    ..Default::default()
                },
                "tpm_type",
            ),
            (
                HypervisorTuning {
                    tpm_socket_path: Some("/run/tpm.sock".to_string()),
                    ..Default::default()
                },
                "tpm_socket_path",
            ),
        ] {
            let error = tuning.validate().unwrap_err();
            assert!(
                error.to_string().contains(field),
                "{field} violation must name the field: {error}"
            );
        }
    }

    #[test]
    fn vm_definition_validation_rejects_invalid_tuning() {
        let mut definition = VmDefinition {
            balloon: None,
            id: VmId::new("vm-1").unwrap(),

            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: "test".to_string(),
            boot: BootSpec::new("kernel-ref").unwrap(),
            compute: ComputeSpec::new(2, 1_073_741_824).unwrap(),
            storage: vec![],
            networks: vec![],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        };
        definition.hypervisor_tuning = Some(HypervisorTuning {
            serial_mode: Some("Hero".to_string()),
            ..Default::default()
        });
        assert!(definition.validate().is_err());
    }

    #[test]
    fn vm_definition_deserialization_rejects_invalid_nested_values() {
        let base = serde_json::json!({
            "id": "vm-1",
            "name": "test",
            "boot": {"kernel": "kernel-ref", "firmware": null, "initial_disk": null},
            "compute": {"vcpus": 2, "memory_bytes": 1024},
            "storage": [{"attachment_id": "disk-0", "storage_ref": "volume-1", "read_only": false}],
            "networks": [{"attachment_id": "nic-0", "network_ref": "network-1", "mac_address": null}],
            "requested_power_state": "stopped",
            "observed_power_state": "unknown",
            "resource_version": 1
        });
        for (pointer, invalid) in [
            ("/name", serde_json::json!(" ")),
            ("/boot/kernel", serde_json::json!("")),
            ("/compute/vcpus", serde_json::json!(0)),
            ("/compute/memory_bytes", serde_json::json!(0)),
            ("/storage/0/attachment_id", serde_json::json!("")),
            ("/storage/0/storage_ref", serde_json::json!(" ")),
            ("/networks/0/attachment_id", serde_json::json!("")),
            ("/networks/0/network_ref", serde_json::json!("")),
        ] {
            let mut candidate = base.clone();
            *candidate.pointer_mut(pointer).unwrap() = invalid;
            assert!(
                serde_json::from_value::<VmDefinition>(candidate).is_err(),
                "accepted invalid value at {pointer}"
            );
        }
    }

    #[test]
    fn vm_definition_rejects_attachment_ids_duplicated_across_kinds() {
        let mut definition = serde_json::from_value::<VmDefinition>(serde_json::json!({
            "id":"vm-1", "name":"test",
            "boot":{"kernel":"kernel","firmware":null,"initial_disk":null},
            "compute":{"vcpus":1,"memory_bytes":1},
            "storage":[{"attachment_id":"device-0","storage_ref":"volume","read_only":false}],
            "networks":[], "requested_power_state":"stopped",
            "observed_power_state":"unknown", "resource_version":1
        }))
        .unwrap();
        definition.networks.push(NetworkAttachmentRef {
            attachment_id: "device-0".to_owned(),
            network_ref: "network".to_owned(),
            mac_address: None,
            addressing: None,
            firewall_policy_json: None,
            l2: None,
        });
        assert!(definition.validate().is_err());
        assert!(
            serde_json::from_value::<VmDefinition>(serde_json::to_value(definition).unwrap())
                .is_err()
        );
    }

    #[test]
    fn vm_definition_rejects_duplicate_network_mac_and_same_network_ip() {
        let attachment =
            |id: &str, network: &str, mac: Option<&str>, ip: Option<&str>| NetworkAttachmentRef {
                attachment_id: id.to_owned(),
                network_ref: network.to_owned(),
                mac_address: mac.map(str::to_string),
                addressing: ip.map(|ip| NicAddressing {
                    ip_address: ip.to_owned(),
                    cidr: "10.0.0.0/24".to_owned(),
                    gateway: "10.0.0.1".to_owned(),
                }),
                firewall_policy_json: None,
                l2: None,
            };
        let definition_with = |networks: Vec<NetworkAttachmentRef>| VmDefinition {
            balloon: None,
            id: VmId::new("vm-1").unwrap(),
            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: "test".to_string(),
            boot: BootSpec::new("kernel-ref").unwrap(),
            compute: ComputeSpec::new(2, 1_073_741_824).unwrap(),
            storage: vec![],
            networks,
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        };

        // Same MAC across different networks is still a duplicate.
        let duplicate_mac = definition_with(vec![
            attachment("nic-1", "net-1", Some("02:00:00:00:00:01"), None),
            attachment("nic-2", "net-2", Some("02:00:00:00:00:01"), None),
        ]);
        let err = duplicate_mac
            .validate()
            .expect_err("duplicate MAC must fail");
        assert!(err.to_string().contains("duplicate MAC"), "{err}");
        assert!(
            serde_json::from_value::<VmDefinition>(serde_json::to_value(&duplicate_mac).unwrap())
                .is_err(),
            "deserialization must reject duplicate MAC addresses"
        );

        // Same IP on the same network is a duplicate; same IP on distinct
        // networks remains valid (isolation/overlapping addressing).
        let duplicate_ip = definition_with(vec![
            attachment("nic-1", "net-1", None, Some("10.0.0.5")),
            attachment("nic-2", "net-1", None, Some("10.0.0.5")),
        ]);
        let err = duplicate_ip
            .validate()
            .expect_err("duplicate same-network IP must fail");
        assert!(err.to_string().contains("duplicate IP"), "{err}");
        assert!(
            serde_json::from_value::<VmDefinition>(serde_json::to_value(&duplicate_ip).unwrap())
                .is_err(),
            "deserialization must reject duplicate same-network IP addresses"
        );

        let distinct = definition_with(vec![
            attachment(
                "nic-1",
                "net-1",
                Some("02:00:00:00:00:01"),
                Some("10.0.0.5"),
            ),
            attachment(
                "nic-2",
                "net-1",
                Some("02:00:00:00:00:02"),
                Some("10.0.0.6"),
            ),
            attachment(
                "nic-3",
                "net-2",
                Some("02:00:00:00:00:03"),
                Some("10.0.0.5"),
            ),
        ]);
        distinct
            .validate()
            .expect("distinct MAC/IP attachments must validate");
    }

    #[test]
    fn vm_definition_rejects_path_unsafe_id() {
        for unsafe_id in ["a/b", "a\\b", "a\0b", ".", ".."] {
            let mut definition = serde_json::from_value::<VmDefinition>(serde_json::json!({
                "id":"vm-1", "name":"test",
                "boot":{"kernel":"kernel","firmware":null,"initial_disk":null},
                "compute":{"vcpus":1,"memory_bytes":1},
                "storage":[], "networks":[], "requested_power_state":"stopped",
                "observed_power_state":"unknown", "resource_version":1
            }))
            .unwrap();
            definition.id = VmId::new(unsafe_id).unwrap();
            assert!(
                definition.validate().is_err(),
                "accepted path-unsafe vm id {unsafe_id:?}"
            );
            let encoded = serde_json::to_value(&definition).unwrap();
            assert!(
                serde_json::from_value::<VmDefinition>(encoded).is_err(),
                "deserialization accepted path-unsafe vm id {unsafe_id:?}"
            );
        }
    }

    #[test]
    fn storage_attachment_ref_rejects_path_unsafe() {
        for (pointer, invalid) in [
            ("/storage/0/attachment_id", serde_json::json!("a/../../b")),
            ("/storage/0/storage_ref", serde_json::json!("a/../b")),
            ("/storage/0/storage_ref", serde_json::json!("a\\b")),
            ("/storage/0/storage_ref", serde_json::json!("\0bad")),
            ("/storage/0/storage_ref", serde_json::json!(".")),
            ("/storage/0/storage_ref", serde_json::json!("..")),
        ] {
            let base = serde_json::json!({
                "id": "vm-1", "name": "test",
                "boot": {"kernel": "kernel-ref", "firmware": null, "initial_disk": null},
                "compute": {"vcpus": 2, "memory_bytes": 1024},
                "storage": [{"attachment_id": "disk-0", "storage_ref": "volume-1", "read_only": false}],
                "networks": [], "requested_power_state": "stopped",
                "observed_power_state": "unknown", "resource_version": 1
            });
            let mut candidate = base.clone();
            *candidate.pointer_mut(pointer).unwrap() = invalid.clone();
            let parsed = serde_json::from_value::<VmDefinition>(candidate);
            assert!(
                parsed.is_err() || parsed.unwrap().validate().is_err(),
                "accepted path-unsafe storage value at {pointer}: {invalid}"
            );
        }
    }

    #[test]
    fn canonical_safe_id_contract_matches_shared_cross_layer_vectors() {
        let max_id = "a".repeat(chv_common::SAFE_ID_MAX_LEN);
        let too_long = "a".repeat(chv_common::SAFE_ID_MAX_LEN + 1);
        for safe in ["vm-1", "VM_2.test", "default", "net-0", max_id.as_str()] {
            require_safe_id(safe, "vm.id").unwrap_or_else(|e| panic!("{safe:?}: {e}"));
            require_safe_network_attachment_id(safe, "network.attachment_id")
                .unwrap_or_else(|e| panic!("{safe:?}: {e}"));
        }
        let rejected = [
            "".to_string(),
            ".".to_string(),
            "..".to_string(),
            "a..b".to_string(),
            "a:b".to_string(),
            "a/b".to_string(),
            "a\\b".to_string(),
            "a b".to_string(),
            "a\tb".to_string(),
            "a\nb".to_string(),
            "a\u{0}b".to_string(),
            "a,b".to_string(),
            "a\u{e9}b".to_string(),
            too_long,
        ];
        for bad in &rejected {
            assert!(
                require_safe_id(bad, "vm.id").is_err(),
                "require_safe_id accepted {bad:?}"
            );
            assert!(
                require_safe_network_attachment_id(bad, "network.attachment_id").is_err(),
                "require_safe_network_attachment_id accepted {bad:?}"
            );
        }
        // Colon-specific error remains distinct for network attachment ids.
        let colon = require_safe_network_attachment_id("a:b", "network.attachment_id")
            .expect_err("colon attachment id must be rejected");
        assert!(
            colon.to_string().contains("must not contain ':'"),
            "{colon}"
        );
    }

    #[test]
    fn network_attachment_ref_rejects_path_unsafe() {
        for (pointer, invalid) in [
            ("/networks/0/attachment_id", serde_json::json!("nic/../x")),
            ("/networks/0/attachment_id", serde_json::json!("nic::a")),
            ("/networks/0/network_ref", serde_json::json!("../evil")),
            ("/networks/0/network_ref", serde_json::json!("a\\b")),
            ("/networks/0/network_ref", serde_json::json!("\0bad")),
            ("/networks/0/network_ref", serde_json::json!(".")),
            ("/networks/0/network_ref", serde_json::json!("..")),
            ("/networks/0/network_ref", serde_json::json!("net::b")),
            ("/networks/0/network_ref", serde_json::json!("net:b")),
        ] {
            let base = serde_json::json!({
                "id": "vm-1", "name": "test",
                "boot": {"kernel": "kernel-ref", "firmware": null, "initial_disk": null},
                "compute": {"vcpus": 2, "memory_bytes": 1024},
                "storage": [], "requested_power_state": "stopped",
                "observed_power_state": "unknown", "resource_version": 1,
                "networks": [{"attachment_id": "nic-0", "network_ref": "network-1", "mac_address": null}]
            });
            let mut candidate = base.clone();
            *candidate.pointer_mut(pointer).unwrap() = invalid.clone();
            let parsed = serde_json::from_value::<VmDefinition>(candidate);
            assert!(
                parsed.is_err() || parsed.unwrap().validate().is_err(),
                "accepted path-unsafe network value at {pointer}: {invalid}"
            );
        }
    }

    #[test]
    fn network_attachment_policy_snapshot_roundtrip_and_normalization() {
        // #355: the firewall policy snapshot rides on the attachment.
        // Absent must keep parsing (old journal entries), an empty string
        // normalizes to None (no Some("") sentinels in durable state),
        // and a real snapshot round-trips verbatim.
        let base = serde_json::json!({
            "id": "vm-1", "name": "test",
            "boot": {"kernel": "kernel-ref", "firmware": null, "initial_disk": null},
            "compute": {"vcpus": 2, "memory_bytes": 1024},
            "storage": [], "requested_power_state": "stopped",
            "observed_power_state": "unknown", "resource_version": 1,
            "networks": [{"attachment_id": "nic-0", "network_ref": "network-1", "mac_address": null}]
        });

        // Absent (pre-#355 journal entries) → None.
        let parsed = serde_json::from_value::<VmDefinition>(base.clone())
            .expect("old journal shape must still parse");
        assert_eq!(parsed.networks[0].firewall_policy_json, None);

        // Empty / whitespace-only → normalized to None.
        for empty in ["", "   "] {
            let mut candidate = base.clone();
            candidate["networks"][0]["firewall_policy_json"] = serde_json::json!(empty);
            let parsed =
                serde_json::from_value::<VmDefinition>(candidate).expect("empty policy must parse");
            assert_eq!(
                parsed.networks[0].firewall_policy_json, None,
                "empty policy must normalize to None"
            );
        }

        // A real snapshot round-trips verbatim.
        let policy = r#"[{"direction":"inbound","action":"accept","protocol":"icmp"}]"#;
        let mut candidate = base.clone();
        candidate["networks"][0]["firewall_policy_json"] = serde_json::json!(policy);
        let parsed = serde_json::from_value::<VmDefinition>(candidate).expect("policy must parse");
        assert_eq!(
            parsed.networks[0].firewall_policy_json.as_deref(),
            Some(policy)
        );
        let reserialized = serde_json::to_value(&parsed).expect("serialize back");
        assert_eq!(
            reserialized["networks"][0]["firewall_policy_json"],
            serde_json::json!(policy)
        );
    }

    #[test]
    fn network_attachment_l2_is_serde_additive_and_fail_closed() {
        // Absent (pre-E03 journal entries) parses as None and reserializes
        // without an `l2` key, keeping pre-E03 definitions byte-identical.
        let base = serde_json::json!({
            "attachment_id": "nic-0", "network_ref": "network-1", "mac_address": null
        });
        let parsed = serde_json::from_value::<NetworkAttachmentRef>(base.clone())
            .expect("pre-E03 shape must parse");
        assert_eq!(parsed.l2, None);
        let reserialized = serde_json::to_value(&parsed).unwrap();
        assert!(
            reserialized.get("l2").is_none(),
            "an absent L2 identity must be omitted from the serialized bytes"
        );

        // Empty/whitespace strings normalize away; an all-default object is
        // dropped entirely rather than persisted as a `Some` sentinel.
        let empty = serde_json::json!({
            "attachment_id": "nic-0", "network_ref": "network-1", "mac_address": null,
            "l2": {
                "uplink_iface": "  ", "l2_segment_id": "",
                "dhcp_mode": " ", "role": ""
            }
        });
        let parsed = serde_json::from_value::<NetworkAttachmentRef>(empty)
            .expect("empty strings are normalized, not rejected");
        assert_eq!(parsed.l2, None);

        // A real identity round-trips verbatim.
        let full = serde_json::json!({
            "attachment_id": "nic-0", "network_ref": "network-1", "mac_address": null,
            "l2": {
                "vlan_id": 100, "uplink_iface": "eno1", "l2_segment_id": "rack-a",
                "mtu": 9000, "dhcp_mode": "external", "migratable": true,
                "role": "tenant"
            }
        });
        let parsed =
            serde_json::from_value::<NetworkAttachmentRef>(full.clone()).expect("valid l2 parses");
        let l2 = parsed.l2.clone().expect("l2 retained");
        assert_eq!(l2.vlan_id, Some(100));
        assert_eq!(l2.uplink_iface.as_deref(), Some("eno1"));
        assert!(l2.migratable);
        assert_eq!(
            serde_json::to_value(&parsed).unwrap()["l2"],
            full["l2"],
            "a valid identity must round-trip verbatim"
        );

        // Out-of-range tags/MTUs and incomplete cluster identities fail
        // closed at the type boundary.
        for bad in [
            serde_json::json!({"vlan_id": 0}),
            serde_json::json!({"vlan_id": 4095}),
            serde_json::json!({"mtu": 1279}),
            serde_json::json!({"mtu": 9001}),
            // tagged without an uplink
            serde_json::json!({"vlan_id": 100}),
            // an untagged cluster identity without an uplink
            serde_json::json!({"l2_segment_id": "rack-a"}),
            serde_json::json!({"role": "migration"}),
            // migratable without a segment
            serde_json::json!({"migratable": true, "uplink_iface": "eno1"}),
            // CHV DHCP on a shared/migratable L2
            serde_json::json!({
                "uplink_iface": "eno1", "l2_segment_id": "rack-a", "dhcp_mode": "chv"
            }),
            serde_json::json!({
                "vlan_id": 100, "uplink_iface": "eno1", "l2_segment_id": "rack-a",
                "dhcp_mode": "chv", "migratable": true
            }),
            // unknown enums
            serde_json::json!({"dhcp_mode": "rogue"}),
            serde_json::json!({"role": "admin"}),
        ] {
            let candidate = serde_json::json!({
                "attachment_id": "nic-0", "network_ref": "network-1",
                "mac_address": null, "l2": bad
            });
            assert!(
                serde_json::from_value::<NetworkAttachmentRef>(candidate).is_err(),
                "bad l2 identity {bad} must be refused"
            );
        }
    }

    #[test]
    fn operation_deserialization_enforces_fingerprint_and_attempt_bounds() {
        let base = serde_json::json!({
            "id": "op-1", "kind": "start_vm", "vm_id": "vm-1",
            "status": "accepted", "request_fingerprint": "sha256:value",
            "attempt_count": 0, "max_attempts": 3
        });
        for (pointer, invalid) in [
            ("/request_fingerprint", serde_json::json!("")),
            ("/max_attempts", serde_json::json!(0)),
            ("/attempt_count", serde_json::json!(4)),
        ] {
            let mut candidate = base.clone();
            *candidate.pointer_mut(pointer).unwrap() = invalid;
            assert!(serde_json::from_value::<Operation>(candidate).is_err());
        }
    }

    #[test]
    fn operation_request_metadata_validation_contract() {
        let valid = OperationRequestMetadata {
            requested_by: "controller-a".to_owned(),
            external_operation_id: "op-42".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        };
        assert_eq!(valid.clone().validate(), Ok(()));
        let legacy = OperationRequestMetadata {
            legacy_generation: Some(7),
            ..valid.clone()
        };
        assert_eq!(legacy.validate(), Ok(()));
        // Values exactly at each input cap are still accepted.
        assert_eq!(
            OperationRequestMetadata {
                request_unix_ms: MAX_REQUEST_UNIX_MS,
                ..valid.clone()
            }
            .validate(),
            Ok(())
        );
        assert_eq!(
            OperationRequestMetadata {
                legacy_generation: Some(i64::MAX as u64),
                ..valid.clone()
            }
            .validate(),
            Ok(())
        );
        for label in [
            "whitespace requester",
            "over-long requester",
            "empty external id",
            "over-long external id",
            "zero timestamp",
            "over-max timestamp",
            "zero generation",
            "over-range generation",
        ] {
            let mut candidate = valid.clone();
            match label {
                "whitespace requester" => candidate.requested_by = "   ".to_owned(),
                "over-long requester" => candidate.requested_by = "x".repeat(1025),
                "empty external id" => candidate.external_operation_id = String::new(),
                "over-long external id" => candidate.external_operation_id = "x".repeat(1025),
                "zero timestamp" => candidate.request_unix_ms = 0,
                "over-max timestamp" => candidate.request_unix_ms = MAX_REQUEST_UNIX_MS + 1,
                "zero generation" => candidate.legacy_generation = Some(0),
                "over-range generation" => candidate.legacy_generation = Some(i64::MAX as u64 + 1),
                _ => unreachable!(),
            }
            assert!(candidate.validate().is_err(), "accepted invalid {label}");
        }
        assert!(
            serde_json::from_str::<OperationRequestMetadata>(
                r#"{"requested_by":"a","external_operation_id":"b","request_unix_ms":1,"legacy_generation":null,"extra":1}"#
            )
            .is_err(),
            "unknown request metadata fields must be rejected"
        );
    }

    #[test]
    fn event_and_ownership_deserialization_reject_zero_versions() {
        let event = serde_json::json!({
            "id": "event-1", "sequence": 0, "operation_id": null,
            "vm_id": null, "kind": "accepted", "payload": {}
        });
        assert!(serde_json::from_value::<OperationEvent>(event).is_err());

        let marker = serde_json::json!({
            "vm_id": "vm-1", "owner_id": "host-1", "ownership": "cell_hv",
            "recovery": "owned_recoverable", "marker_version": 0
        });
        assert!(serde_json::from_value::<OwnershipMarker>(marker).is_err());
    }

    fn operation_json(kind: &str) -> serde_json::Value {
        serde_json::json!({
            "id": "op-1", "kind": kind,
            "status": "accepted", "request_fingerprint": "sha256:value",
            "attempt_count": 0, "max_attempts": 3,
        })
    }

    #[test]
    fn operation_subject_roundtrip_vm_and_volume() {
        let vm_id = VmId::new("vm-a").unwrap();
        let volume_id = VolumeId::new("vol-a").unwrap();

        // Existing VM rows keep the legacy `vm_id` wire shape exactly.
        let vm_op = Operation {
            id: OperationId::new("op-vm").unwrap(),
            kind: OperationKind::StartVm,
            subject: OperationSubject::Vm(vm_id.clone()),
            status: OperationStatus::Accepted,
            request_fingerprint: "sha256:value".to_owned(),
            attempt_count: 0,
            max_attempts: 3,
        };
        let encoded = serde_json::to_value(&vm_op).unwrap();
        assert_eq!(encoded.get("vm_id"), Some(&serde_json::json!("vm-a")));
        assert!(encoded.get("volume_id").is_none());
        assert_eq!(serde_json::from_value::<Operation>(encoded).unwrap(), vm_op);

        // Volume rows carry `volume_id` and no `vm_id`.
        let volume_op = Operation {
            id: OperationId::new("op-volume").unwrap(),
            kind: OperationKind::SnapshotVolume,
            subject: OperationSubject::Volume(volume_id.clone()),
            status: OperationStatus::Accepted,
            request_fingerprint: "sha256:value".to_owned(),
            attempt_count: 0,
            max_attempts: 3,
        };
        let encoded = serde_json::to_value(&volume_op).unwrap();
        assert_eq!(encoded.get("volume_id"), Some(&serde_json::json!("vol-a")));
        assert!(encoded.get("vm_id").is_none());
        assert_eq!(
            serde_json::from_value::<Operation>(encoded).unwrap(),
            volume_op
        );

        // Both / neither / wrong-class subjects fail closed.
        let mut with_both = operation_json("start_vm");
        with_both["vm_id"] = serde_json::json!("vm-a");
        with_both["volume_id"] = serde_json::json!("vol-a");
        assert!(serde_json::from_value::<Operation>(with_both).is_err());
        let with_neither = operation_json("start_vm");
        assert!(serde_json::from_value::<Operation>(with_neither).is_err());
        // A volume subject on a VM-kind operation fails subject validation.
        let mut mismatched = operation_json("start_vm");
        mismatched["volume_id"] = serde_json::json!("vol-a");
        assert!(serde_json::from_value::<Operation>(mismatched).is_err());
    }

    #[test]
    fn restore_snapshot_is_vm_subject_and_restart_is_in_doubt() {
        let restore = Operation {
            id: OperationId::new("op-vm-restore").unwrap(),
            kind: OperationKind::RestoreSnapshot,
            subject: OperationSubject::Vm(VmId::new("vm-a").unwrap()),
            status: OperationStatus::Running,
            request_fingerprint: "sha256:value".to_owned(),
            attempt_count: 1,
            max_attempts: 3,
        };
        assert!(!OperationKind::RestoreSnapshot.is_volume_subject());
        assert!(restore.validate().is_ok());
        // RestoreSnapshot keeps the ordinary running-interrupted restart
        // policy: never resumed as a paused VM snapshot, always inspected.
        assert_eq!(
            restore.restart_policy(true, true),
            OperationRestartPolicy::InspectRequired
        );
        // A volume subject is rejected for a VM-kind restore.
        let mismatched = Operation {
            subject: OperationSubject::Volume(VolumeId::new("vol-a").unwrap()),
            ..restore
        };
        assert!(mismatched.validate().is_err());
    }

    #[test]
    fn interrupted_running_inject_nmi_requires_inspection_and_never_replays() {
        let nmi = Operation {
            id: OperationId::new("op-vm-nmi").unwrap(),
            kind: OperationKind::InjectNmiVm,
            subject: OperationSubject::Vm(VmId::new("vm-a").unwrap()),
            status: OperationStatus::Running,
            request_fingerprint: "sha256:value".to_owned(),
            attempt_count: 1,
            max_attempts: 3,
        };
        assert!(!OperationKind::InjectNmiVm.is_volume_subject());
        assert_eq!(
            serde_json::to_value(OperationKind::InjectNmiVm).unwrap(),
            serde_json::json!("inject_nmi_vm")
        );
        assert!(nmi.validate().is_ok());
        // Even when the VM snapshot paused marker is set, NMI is never
        // resumed or replayed after an interrupted Running attempt: the
        // first interrupt may already have reached the guest.
        assert_eq!(
            nmi.restart_policy(true, false),
            OperationRestartPolicy::InspectRequired
        );
        assert_eq!(
            nmi.restart_policy(true, true),
            OperationRestartPolicy::InspectRequired
        );
        // A volume subject is rejected for a VM-subject NMI operation.
        let mismatched = Operation {
            subject: OperationSubject::Volume(VolumeId::new("vol-a").unwrap()),
            ..nmi
        };
        assert!(mismatched.validate().is_err());
    }

    #[test]
    fn running_snapshot_restart_is_in_doubt() {
        let volume_op = Operation {
            id: OperationId::new("op-snap-running").unwrap(),
            kind: OperationKind::SnapshotVolume,
            subject: OperationSubject::Volume(VolumeId::new("vol-a").unwrap()),
            status: OperationStatus::Running,
            request_fingerprint: "sha256:value".to_owned(),
            attempt_count: 1,
            max_attempts: 3,
        };
        // A live process claim is not a restart candidate; after the durable
        // restart marker it is in doubt and must be inspected, never retried.
        assert_eq!(
            volume_op.restart_policy(false, false),
            OperationRestartPolicy::InFlight
        );
        assert_eq!(
            volume_op.restart_policy(true, false),
            OperationRestartPolicy::InspectRequired
        );
        // Accepted operations are always safe to (re)schedule.
        let mut accepted = volume_op.clone();
        accepted.status = OperationStatus::Accepted;
        accepted.attempt_count = 0;
        assert_eq!(
            accepted.restart_policy(true, false),
            OperationRestartPolicy::Ready
        );
    }

    #[test]
    fn paused_snapshot_restart_attempts_resume_then_requires_inspection() {
        let snapshot = Operation {
            id: OperationId::new("op-vm-snap").unwrap(),
            kind: OperationKind::SnapshotVm,
            subject: OperationSubject::Vm(VmId::new("vm-a").unwrap()),
            status: OperationStatus::Running,
            request_fingerprint: "sha256:value".to_owned(),
            attempt_count: 1,
            max_attempts: 3,
        };
        // With the durable paused marker the VM is best-effort resumed, but
        // the operation is still surfaced for inspection: the copy is never
        // re-run blindly.
        assert_eq!(
            snapshot.restart_policy(true, true),
            OperationRestartPolicy::ResumePausedVmSnapshotThenInspect
        );
        // Without the marker there is no resume action to take.
        assert_eq!(
            snapshot.restart_policy(true, false),
            OperationRestartPolicy::InspectRequired
        );
        // The paused marker is only meaningful for VM snapshots.
        let volume = Operation {
            kind: OperationKind::SnapshotVolume,
            subject: OperationSubject::Volume(VolumeId::new("vol-a").unwrap()),
            ..snapshot
        };
        assert_eq!(
            volume.restart_policy(true, true),
            OperationRestartPolicy::InspectRequired
        );
    }

    #[test]
    fn migration_phase_cleanup_pending_roundtrips() {
        assert_eq!(MigrationPhase::CleanupPending.as_str(), "cleanup_pending");
        assert_eq!(
            MigrationPhase::parse("cleanup_pending").unwrap(),
            MigrationPhase::CleanupPending
        );
        assert_eq!(
            serde_json::to_value(MigrationPhase::CleanupPending).unwrap(),
            serde_json::json!("cleanup_pending")
        );
        assert_eq!(
            serde_json::from_value::<MigrationPhase>(serde_json::json!("cleanup_pending")).unwrap(),
            MigrationPhase::CleanupPending
        );
        assert!(MigrationPhase::parse("cleanup_pending_unknown").is_err());
    }

    #[test]
    fn migration_mode_and_role_reject_unknown_or_unsupported_values() {
        assert_eq!(
            MigrationMode::parse("shared_storage_memory").unwrap(),
            MigrationMode::SharedStorageMemory
        );
        for unsupported in ["local_precopy", "pause_first", "SHARED_STORAGE_MEMORY", ""] {
            match MigrationMode::parse(unsupported) {
                Err(ChvError::InvalidArgument { field, .. }) => {
                    assert_eq!(field, "migration.mode");
                }
                other => {
                    panic!("expected typed invalid argument for {unsupported:?}, got {other:?}")
                }
            }
        }
        for unsupported in ["local_precopy", "pause_first", "unknown"] {
            let json = serde_json::json!(unsupported);
            assert!(serde_json::from_value::<MigrationMode>(json).is_err());
        }
        assert_eq!(
            serde_json::from_str::<MigrationMode>(r#""shared_storage_memory""#).unwrap(),
            MigrationMode::SharedStorageMemory
        );
        assert_eq!(
            MigrationRole::parse("source").unwrap(),
            MigrationRole::Source
        );
        assert_eq!(
            MigrationRole::parse("destination").unwrap(),
            MigrationRole::Destination
        );
        assert!(matches!(
            MigrationRole::parse("peer"),
            Err(ChvError::InvalidArgument { field, .. }) if field == "migration.role"
        ));
        assert!(serde_json::from_str::<MigrationRole>(r#""other""#).is_err());
    }

    #[test]
    fn migration_operation_ids_are_deterministic_and_bounded() {
        let migration_id = MigrationId::new("mig-42").unwrap();
        assert_eq!(
            migration_operation_id(&migration_id, MigrationRole::Source)
                .unwrap()
                .as_str(),
            "migration:mig-42:source"
        );
        assert_eq!(
            migration_operation_id(&migration_id, MigrationRole::Destination)
                .unwrap()
                .as_str(),
            "migration:mig-42:destination"
        );
        assert_eq!(
            migration_cancel_operation_id(&migration_id, MigrationRole::Source)
                .unwrap()
                .as_str(),
            "migration:mig-42:cancel:source"
        );
        assert_eq!(
            migration_cancel_operation_id(&migration_id, MigrationRole::Destination)
                .unwrap()
                .as_str(),
            "migration:mig-42:cancel:destination"
        );
        let too_long = MigrationId::new("m".repeat(200)).unwrap();
        assert!(matches!(
            migration_operation_id(&too_long, MigrationRole::Source),
            Err(ChvError::InvalidArgument { .. })
        ));
        assert!(matches!(
            migration_cancel_operation_id(&too_long, MigrationRole::Destination),
            Err(ChvError::InvalidArgument { .. })
        ));
    }

    #[test]
    fn migration_receiver_url_validation_preserves_network_isolated_code() {
        assert_eq!(
            parse_migration_receiver_url("tcp://10.0.0.2:49152").unwrap(),
            ("10.0.0.2".parse::<std::net::Ipv4Addr>().unwrap(), 49152)
        );
        assert_eq!(
            validate_migration_receiver_url("tcp://192.0.2.20:49200").unwrap(),
            ("192.0.2.20".parse::<std::net::Ipv4Addr>().unwrap(), 49200)
        );
        for invalid in [
            "",
            "http://10.0.0.2:49152",
            "10.0.0.2:49152",
            "tcp://127.0.0.1:49152",
            "tcp://0.0.0.0:49152",
            "tcp://224.0.0.1:49152",
            "tcp://255.255.255.255:49152",
            "tcp://169.254.1.2:49152",
            "tcp://localhost:49152",
            "tcp://user@10.0.0.2:49152",
            "tcp://10.0.0.2:49152/path",
            "tcp://10.0.0.2:+49152",
            "tcp://10.0.0.2:049152",
            "tcp://10.0.0.2:49151",
            "tcp://10.0.0.2:49201",
            "tcp://10.0.0.2:not-a-port",
        ] {
            assert!(
                parse_migration_receiver_url(invalid).is_err(),
                "{invalid:?}"
            );
            assert!(
                matches!(
                    validate_migration_receiver_url(invalid),
                    Err(ChvError::Precondition { code, .. })
                        if code == "MIGRATION_NETWORK_UNISOLATED"
                ),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn canonical_mac_validation_rejects_malformed_and_requires_lowercase_in_core_refs() {
        assert_eq!(
            canonical_mac_address("02:00:00:00:00:0a", "network.mac_address").unwrap(),
            "02:00:00:00:00:0a"
        );
        assert_eq!(
            canonical_mac_address("02:00:00:00:00:0A", "network.mac_address").unwrap(),
            "02:00:00:00:00:0a",
            "the normalizing helper canonicalizes uppercase hex input"
        );
        assert!(require_canonical_mac_address("02:00:00:00:00:0a", "network.mac_address").is_ok());
        assert!(
            require_canonical_mac_address("02:00:00:00:00:0A", "network.mac_address").is_err(),
            "the Core definition requires lowercase canonical octets"
        );

        for malformed in [
            "",
            "not-a-mac",
            "02:00:00:00:00",
            "02:00:00:00:00:00:00",
            "02-00-00-00-00-01",
            "02:00:00:00:00:0g",
            " 02:00:00:00:00:01",
            "02:00:00:00:00:01 ",
            "02:00:00:00:00:01\n",
            "02:00:00:00:00:0\u{1}",
            "02:00:00:00:00:0\t",
            "02:00:00:00:00:01:",
            "02:00:00:00:00:1",
        ] {
            assert!(
                canonical_mac_address(malformed, "network.mac_address").is_err(),
                "malformed MAC {malformed:?} must be rejected"
            );
            assert!(
                require_canonical_mac_address(malformed, "network.mac_address").is_err(),
                "malformed MAC {malformed:?} must be rejected in strict mode"
            );
            let attachment = NetworkAttachmentRef {
                attachment_id: "nic-0".into(),
                network_ref: "net-0".into(),
                mac_address: Some(malformed.into()),
                addressing: None,
                firewall_policy_json: None,
                l2: None,
            };
            assert!(
                attachment.validate().is_err(),
                "NetworkAttachmentRef::validate must reject {malformed:?}"
            );
        }

        let uppercase = NetworkAttachmentRef {
            attachment_id: "nic-0".into(),
            network_ref: "net-0".into(),
            mac_address: Some("02:00:00:00:00:0A".into()),
            addressing: None,
            firewall_policy_json: None,
            l2: None,
        };
        assert!(
            uppercase.validate().is_err(),
            "NetworkAttachmentRef::validate rejects non-lowercase canonical MACs"
        );
        let valid = NetworkAttachmentRef {
            attachment_id: "nic-0".into(),
            network_ref: "net-0".into(),
            mac_address: Some("02:00:00:00:00:0a".into()),
            addressing: None,
            firewall_policy_json: None,
            l2: None,
        };
        valid.validate().expect("valid Core attachment MAC");
    }

    #[test]
    fn nic_addressing_validation_rejects_direct_serde_invalid_values() {
        let parse = |value: serde_json::Value| -> Result<NetworkAttachmentRef, serde_json::Error> {
            serde_json::from_value(value)
        };
        let attachment = |ip: &str, cidr: &str, gateway: &str| {
            serde_json::json!({
                "attachment_id": "nic-0",
                "network_ref": "net-0",
                "addressing": {
                    "ip_address": ip,
                    "cidr": cidr,
                    "gateway": gateway,
                }
            })
        };
        assert!(parse(attachment("10.200.0.10", "10.200.0.0/24", "10.200.0.1")).is_ok());
        for (ip, cidr, gateway, label) in [
            (
                "10.200.0.10",
                "10.200.0.5/24",
                "10.200.0.1",
                "noncanonical CIDR",
            ),
            ("10.200.0.10", "10.200.0.0/31", "10.200.0.1", "/31 CIDR"),
            ("10.200.0.10", "10.200.0.0/32", "10.200.0.10", "/32 CIDR"),
            ("10.200.0.10", "bogus", "10.200.0.1", "malformed CIDR"),
            (
                "10.200.1.10",
                "10.200.0.0/24",
                "10.200.0.1",
                "out of subnet",
            ),
            (
                "10.200.0.0",
                "10.200.0.0/24",
                "10.200.0.1",
                "network address ip",
            ),
            (
                "10.200.0.255",
                "10.200.0.0/24",
                "10.200.0.1",
                "broadcast ip",
            ),
            (
                "10.200.0.1",
                "10.200.0.0/24",
                "10.200.0.1",
                "equal ip/gateway",
            ),
            (
                "10.200.0.10",
                "10.200.0.0/24",
                "10.200.0.0",
                "network gateway",
            ),
            (
                "10.200.0.10",
                "10.200.0.0/24",
                "10.200.0.255",
                "broadcast gateway",
            ),
            (
                "10.200.0.10",
                "10.200.0.0/24",
                "10.200.1.1",
                "out-of-subnet gateway",
            ),
            (
                "10.200.0.10",
                "10.200.0.0/24",
                "0.0.0.0",
                "reserved gateway",
            ),
            ("10.200.0.10", "10.200.0.0/24", "", "empty gateway"),
            ("", "10.200.0.0/24", "10.200.0.1", "empty ip"),
        ] {
            let error = parse(attachment(ip, cidr, gateway))
                .expect_err(&format!("{label}: direct Core attachment must be rejected"));
            assert!(
                error.to_string().contains("invalid argument")
                    || error.to_string().contains("network.addressing"),
                "{label}: expected Core validation rejection, got {error}"
            );
            let direct = NetworkAttachmentRef {
                attachment_id: "nic-0".into(),
                network_ref: "net-0".into(),
                mac_address: None,
                addressing: Some(NicAddressing {
                    ip_address: ip.into(),
                    cidr: cidr.into(),
                    gateway: gateway.into(),
                }),
                firewall_policy_json: None,
                l2: None,
            };
            assert!(
                matches!(direct.validate(), Err(ChvError::InvalidArgument { .. })),
                "{label}: expected InvalidArgument from NetworkAttachmentRef::validate"
            );
        }
    }

    #[test]
    fn snapshot_clone_fingerprint_binds_source_target_generation() {
        let source = VolumeId::new("vol-source").unwrap();
        let other_source = VolumeId::new("vol-other").unwrap();
        let target = VolumeId::new("vol-target").unwrap();
        let other_target = VolumeId::new("vol-other-target").unwrap();
        let generation = ResourceVersion::new(7).unwrap();
        let other_generation = ResourceVersion::new(8).unwrap();

        let base = snapshot_volume_fingerprint(&source, "snap-1", generation).unwrap();
        assert_eq!(
            base,
            snapshot_volume_fingerprint(&source, "snap-1", generation).unwrap()
        );
        assert_ne!(
            base,
            snapshot_volume_fingerprint(&other_source, "snap-1", generation).unwrap()
        );
        assert_ne!(
            base,
            snapshot_volume_fingerprint(&source, "snap-2", generation).unwrap()
        );
        assert_ne!(
            base,
            snapshot_volume_fingerprint(&source, "snap-1", other_generation).unwrap()
        );

        let clone = clone_volume_fingerprint(&source, &target, "snap-1", generation).unwrap();
        assert_ne!(
            clone,
            clone_volume_fingerprint(&other_source, &target, "snap-1", generation).unwrap()
        );
        assert_ne!(
            clone,
            clone_volume_fingerprint(&source, &other_target, "snap-1", generation).unwrap()
        );
        assert_ne!(
            clone,
            clone_volume_fingerprint(&source, &target, "snap-2", generation).unwrap()
        );
        assert_ne!(
            clone,
            clone_volume_fingerprint(&source, &target, "snap-1", other_generation).unwrap()
        );
    }

    #[test]
    fn vm_metadata_is_serde_additive_and_omitted_when_default() {
        let pre_b2 = r#"{
            "id":"vm-1",
            "name":"test",
            "boot":{"kernel":"kernel-ref","firmware":null,"initial_disk":null},
            "compute":{"vcpus":2,"memory_bytes":1073741824},
            "storage":[],
            "networks":[],
            "requested_power_state":"stopped",
            "observed_power_state":"unknown",
            "resource_version":1
        }"#;
        let decoded: VmDefinition = serde_json::from_str(pre_b2).unwrap();
        assert_eq!(decoded.display_name, None);
        assert_eq!(decoded.description, None);
        assert!(decoded.labels.is_empty());
        let encoded = serde_json::to_string(&decoded).unwrap();
        assert!(!encoded.contains("display_name"), "{encoded}");
        assert!(!encoded.contains("description"), "{encoded}");
        assert!(!encoded.contains("labels"), "{encoded}");
        let decoded_with_metadata: VmDefinition = serde_json::from_str(
            r#"{
                "id":"vm-1",
                "name":"test",
                "display_name":"Web 01",
                "description":"customer web tier",
                "labels":{"env":"prod","tier":"web"},
                "boot":{"kernel":"kernel-ref","firmware":null,"initial_disk":null},
                "compute":{"vcpus":2,"memory_bytes":1073741824},
                "storage":[],
                "networks":[],
                "requested_power_state":"stopped",
                "observed_power_state":"unknown",
                "resource_version":1
            }"#,
        )
        .unwrap();
        assert_eq!(
            decoded_with_metadata.display_name.as_deref(),
            Some("Web 01")
        );
        assert_eq!(
            decoded_with_metadata.description.as_deref(),
            Some("customer web tier")
        );
        assert_eq!(
            decoded_with_metadata.labels.get("env").map(String::as_str),
            Some("prod")
        );
        let encoded = serde_json::to_string(&decoded_with_metadata).unwrap();
        let round_trip: VmDefinition = serde_json::from_str(&encoded).unwrap();
        assert_eq!(round_trip, decoded_with_metadata);
    }

    #[test]
    fn vm_metadata_validation_is_bounded_and_rejects_unsafe_values() {
        for invalid in [
            String::new(),
            "bad/name".to_string(),
            "line\nbreak".to_string(),
            "x".repeat(MAX_VM_DISPLAY_NAME_CHARS + 1),
        ] {
            assert!(
                validate_vm_display_name(&invalid).is_err(),
                "accepted invalid display name {invalid:?}"
            );
        }
        for invalid in [
            "line\nbreak".to_string(),
            "tab\tvalue".to_string(),
            "x".repeat(MAX_VM_DESCRIPTION_CHARS + 1),
        ] {
            assert!(
                validate_vm_description(&invalid).is_err(),
                "accepted invalid description {invalid:?}"
            );
        }
        assert!(validate_vm_description("café web tier").is_ok());

        for (key, value) in [
            ("", "ok"),
            ("-leading", "ok"),
            ("bad key", "ok"),
            ("env", "line\nbreak"),
            ("env", "café"),
            ("env", &"x".repeat(MAX_VM_LABEL_VALUE_CHARS + 1)),
        ] {
            let mut labels = BTreeMap::new();
            labels.insert(key.to_string(), value.to_string());
            assert!(
                validate_vm_labels(&labels).is_err(),
                "accepted invalid label {key:?}={value:?}"
            );
        }
        let mut too_many = BTreeMap::new();
        for index in 0..=MAX_VM_LABELS {
            too_many.insert(format!("k{index}"), "v".to_string());
        }
        assert!(validate_vm_labels(&too_many).is_err());

        let mut safe = BTreeMap::new();
        safe.insert("app.kubernetes.io/name".to_string(), "web-01".to_string());
        assert!(validate_vm_labels(&safe).is_ok());
    }

    #[test]
    fn vm_platform_identity_is_serde_additive_and_validated() {
        let base = serde_json::json!({
            "id": "vm-1", "name": "test",
            "boot": {"kernel": "kernel-ref", "firmware": null, "initial_disk": null},
            "compute": {"vcpus": 2, "memory_bytes": 1024},
            "storage": [], "networks": [],
            "requested_power_state": "stopped",
            "observed_power_state": "unknown", "resource_version": 1
        });
        let parsed: VmDefinition =
            serde_json::from_value(base.clone()).expect("pre-identity journal must parse");
        assert_eq!(parsed.platform, None);
        let reserialized = serde_json::to_value(&parsed).unwrap();
        assert!(
            reserialized.get("platform").is_none(),
            "absent identity must stay omitted from serialized definition bytes"
        );

        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let mut with_platform = base.clone();
        with_platform["platform"] = serde_json::json!({
            "uuid": uuid,
            "oem_strings": ["asset-01", "rack-2"]
        });
        let parsed: VmDefinition =
            serde_json::from_value(with_platform.clone()).expect("valid identity must parse");
        assert_eq!(
            parsed.platform,
            Some(PlatformIdentity {
                uuid: uuid.to_string(),
                oem_strings: vec!["asset-01".to_string(), "rack-2".to_string()],
            })
        );
        parsed.validate().unwrap();
        assert_eq!(
            serde_json::to_value(&parsed).unwrap()["platform"],
            with_platform["platform"]
        );

        let mut no_oem = base.clone();
        no_oem["platform"] = serde_json::json!({"uuid": uuid});
        let parsed: VmDefinition = serde_json::from_value(no_oem).expect("oem_strings defaults");
        let serialized = serde_json::to_value(&parsed).unwrap();
        assert_eq!(serialized["platform"], serde_json::json!({"uuid": uuid}));
        assert!(
            serialized["platform"].get("oem_strings").is_none(),
            "empty oem_strings must be omitted"
        );

        for (label, platform) in [
            (
                "uppercase uuid",
                serde_json::json!({"uuid": "550E8400-E29B-41D4-A716-446655440000"}),
            ),
            (
                "unknown platform key",
                serde_json::json!({"uuid": uuid, "bogus": true}),
            ),
            (
                "empty oem string",
                serde_json::json!({"uuid": uuid, "oem_strings": [""]}),
            ),
            (
                "too many oem strings",
                serde_json::json!({"uuid": uuid, "oem_strings": ["x","x","x","x","x","x","x","x","x"]}),
            ),
            (
                "control oem string",
                serde_json::json!({"uuid": uuid, "oem_strings": ["bad\nvalue"]}),
            ),
        ] {
            let mut candidate = base.clone();
            candidate["platform"] = platform;
            let result = serde_json::from_value::<VmDefinition>(candidate);
            assert!(
                result.is_err(),
                "{label} must be rejected at the Core definition boundary"
            );
        }
    }
    #[test]
    fn compute_spec_cpu_placement_is_additive_and_round_trips() {
        let base = ComputeSpec::new(4, 1024).unwrap();
        let encoded = serde_json::to_value(&base).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({"vcpus": 4, "memory_bytes": 1024}),
            "absent placement must not add durable keys"
        );
        let decoded: ComputeSpec = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, base);
        assert_eq!(decoded.topology, None);
        assert_eq!(decoded.core_scheduling, None);

        let topology = CpuTopology {
            threads_per_core: 2,
            cores_per_die: 2,
            dies_per_package: 1,
            packages: 1,
        };
        let placed =
            ComputeSpec::new_with_placement(4, 1024, Some(topology), Some(CoreScheduling::Off))
                .unwrap();
        let encoded = serde_json::to_value(&placed).unwrap();
        assert_eq!(
            encoded["topology"],
            serde_json::json!({
                "threads_per_core": 2,
                "cores_per_die": 2,
                "dies_per_package": 1,
                "packages": 1
            })
        );
        assert_eq!(encoded["core_scheduling"], serde_json::json!("Off"));
        assert_eq!(
            serde_json::from_value::<ComputeSpec>(encoded).unwrap(),
            placed
        );

        for (value, wire) in [
            (CoreScheduling::Vm, "Vm"),
            (CoreScheduling::Vcpu, "Vcpu"),
            (CoreScheduling::Off, "Off"),
        ] {
            assert_eq!(
                serde_json::to_value(value).unwrap(),
                serde_json::json!(wire)
            );
        }
    }

    #[test]
    fn compute_spec_rejects_invalid_partial_and_unsupported_cpu_placement() {
        let mismatch = CpuTopology {
            threads_per_core: 1,
            cores_per_die: 3,
            dies_per_package: 1,
            packages: 1,
        };
        let error = ComputeSpec::new_with_placement(4, 1024, Some(mismatch), None).unwrap_err();
        assert!(
            matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "compute.topology"),
            "product mismatch must be InvalidArgument: {error:?}"
        );

        let partial = r#"{
            "vcpus": 4,
            "memory_bytes": 1024,
            "topology": {"threads_per_core": 1, "cores_per_die": 4, "dies_per_package": 1}
        }"#;
        assert!(serde_json::from_str::<ComputeSpec>(partial).is_err());
        let unknown = r#"{
            "vcpus": 4,
            "memory_bytes": 1024,
            "topology": {
                "threads_per_core": 1,
                "cores_per_die": 4,
                "dies_per_package": 1,
                "packages": 1,
                "extra": 1
            }
        }"#;
        assert!(serde_json::from_str::<ComputeSpec>(unknown).is_err());
        for bad_schedule in ["vm", "vcpu", "off", "Bogus"] {
            let json = serde_json::json!({
                "vcpus": 4,
                "memory_bytes": 1024,
                "core_scheduling": bad_schedule
            });
            assert!(
                serde_json::from_value::<ComputeSpec>(json).is_err(),
                "invalid core_scheduling {bad_schedule:?} must be rejected"
            );
        }
        let too_many = serde_json::json!({
            "vcpus": MAX_SUPPORTED_VCPUS + 1,
            "memory_bytes": 1024
        });
        assert!(serde_json::from_value::<ComputeSpec>(too_many).is_err());

        #[cfg(target_arch = "x86_64")]
        {
            let smt4 = CpuTopology {
                threads_per_core: 4,
                cores_per_die: 1,
                dies_per_package: 1,
                packages: 1,
            };
            assert!(ComputeSpec::new_with_placement(4, 1024, Some(smt4), None).is_err());
        }

        // Named profile input resolves at the boundary and never survives in
        // the durable form. `standard` stores no extra fields; unsupported
        // profiles fail closed with typed Unimplemented.
        let standard: ComputeSpec = serde_json::from_value(serde_json::json!({
            "vcpus": 2,
            "memory_bytes": 1024,
            "profile": "standard"
        }))
        .unwrap();
        assert_eq!(standard, ComputeSpec::new(2, 1024).unwrap());
        assert!(!serde_json::to_string(&standard)
            .unwrap()
            .contains("profile"));
        for profile in ["dedicated", "numa-aligned"] {
            let error = serde_json::from_value::<ComputeSpec>(serde_json::json!({
                "vcpus": 2,
                "memory_bytes": 1024,
                "profile": profile
            }))
            .unwrap_err();
            assert!(
                error.to_string().contains("not implemented in slice 1"),
                "{profile} must fail with truthful slice-1 refusal: {error}"
            );
        }
        let error = serde_json::from_value::<ComputeSpec>(serde_json::json!({
            "vcpus": 2,
            "memory_bytes": 1024,
            "profile": "standard",
            "core_scheduling": "Off"
        }))
        .unwrap_err();
        assert!(
            error.to_string().contains("cannot be combined"),
            "profile plus explicit knobs must be rejected: {error}"
        );

        let standard =
            resolve_cpu_placement(2, Some(PerformanceProfile::Standard), None, None).unwrap();
        assert_eq!(standard, ResolvedCpuPlacement::default());
        for profile in [
            PerformanceProfile::Dedicated,
            PerformanceProfile::NumaAligned,
        ] {
            let error = resolve_cpu_placement(2, Some(profile), None, None).unwrap_err();
            assert!(
                matches!(error, ChvError::Unimplemented { .. }),
                "{profile:?} must be Unimplemented, got {error:?}"
            );
        }
    }

    #[test]
    fn migration_definition_refuses_explicit_cpu_placement_without_control_plane_carrier() {
        let base = VmDefinition {
            id: VmId::new("vm-placement-migration").unwrap(),
            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: "placement-migration".to_string(),
            boot: BootSpec::new("kernel-ref").unwrap(),
            compute: ComputeSpec::new(2, 1024).unwrap(),
            storage: vec![],
            networks: vec![],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            balloon: None,
            platform: Some(PlatformIdentity::new(
                "550e8400-e29b-41d4-a716-446655440000",
            )),
            media: Vec::new(),
            boot_order: Vec::new(),
        };
        let topology = CpuTopology {
            threads_per_core: 1,
            cores_per_die: 2,
            dies_per_package: 1,
            packages: 1,
        };
        for (label, compute) in [
            (
                "topology",
                ComputeSpec::new_with_placement(2, 1024, Some(topology), None).unwrap(),
            ),
            (
                "core_scheduling",
                ComputeSpec::new_with_placement(2, 1024, None, Some(CoreScheduling::Off)).unwrap(),
            ),
            (
                "both",
                ComputeSpec::new_with_placement(
                    2,
                    1024,
                    Some(topology),
                    Some(CoreScheduling::Vcpu),
                )
                .unwrap(),
            ),
        ] {
            let mut definition = base.clone();
            definition.compute = compute;
            let error = validate_migration_definition(&definition, "local").unwrap_err();
            assert!(
                matches!(
                    &error,
                    ChvError::Precondition { code, reason }
                        if code == "MIGRATION_UNSUPPORTED_CPU_PLACEMENT"
                            && reason.contains("no durable control-plane carrier")
                ),
                "{label} must be refused before destination rebuild: {error:?}"
            );
        }
    }

    #[test]
    fn balloon_is_additive_opt_in_and_bounded_by_memory() {
        let definition: VmDefinition = serde_json::from_value(serde_json::json!({
            "id": "vm-balloon",
            "name": "vm-balloon",
            "boot": {"kernel": "kernel-ref"},
            "compute": {"vcpus": 2, "memory_bytes": 1024},
            "storage": [],
            "networks": [],
            "requested_power_state": "stopped",
            "observed_power_state": "unknown",
            "resource_version": 1
        }))
        .unwrap();
        assert_eq!(definition.balloon, None);
        let absent = serde_json::to_value(&definition).unwrap();
        assert!(
            absent.get("balloon").is_none(),
            "absent balloon must omit the key: {absent}"
        );

        let mut configured = definition.clone();
        configured.balloon = Some(chv_common::balloon::BalloonConfig::default());
        let encoded = serde_json::to_value(&configured).unwrap();
        let decoded: VmDefinition = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, configured);

        let mut invalid = configured.clone();
        invalid.balloon = Some(chv_common::balloon::BalloonConfig {
            size_bytes: 1024,
            ..Default::default()
        });
        assert!(
            invalid.validate().is_err(),
            "balloon at RAM must be refused"
        );

        let mut disabled = configured.clone();
        disabled.balloon = Some(chv_common::balloon::BalloonConfig {
            enabled: false,
            ..Default::default()
        });
        assert!(
            disabled.validate().is_err(),
            "enabled:false must be refused"
        );
    }

    #[test]
    fn hugepage_tuning_is_additive_and_validates_coherence_and_alignment() {
        assert!(HypervisorTuning::KNOWN_FIELDS.contains(&"memory_hugepage_size_bytes"));
        let tuning: HypervisorTuning =
            serde_json::from_str(r#"{"memory_hugepages":true}"#).unwrap();
        assert_eq!(tuning.memory_hugepages, Some(true));
        assert_eq!(tuning.memory_hugepage_size_bytes, None);
        let encoded = serde_json::to_value(&tuning).unwrap();
        assert!(
            encoded.get("memory_hugepage_size_bytes").is_none(),
            "absent size must omit key: {encoded}"
        );
        let sized = HypervisorTuning {
            memory_hugepages: Some(true),
            memory_hugepage_size_bytes: Some(2_097_152),
            ..Default::default()
        };
        let encoded = serde_json::to_value(&sized).unwrap();
        assert_eq!(
            encoded.get("memory_hugepage_size_bytes"),
            Some(&serde_json::json!(2_097_152))
        );
        assert_eq!(
            serde_json::from_value::<HypervisorTuning>(encoded).unwrap(),
            sized
        );
        assert!(sized.validate().is_ok());
        assert!(sized.validate_for_memory(4_194_304).is_ok());
        let alignment = sized.validate_for_memory(4_194_305).unwrap_err();
        assert!(
            matches!(alignment, ChvError::InvalidArgument { ref field, .. } if field == "hypervisor_tuning.memory_hugepage_size_bytes"),
            "{alignment:?}"
        );

        let incoherent = HypervisorTuning {
            memory_hugepages: Some(false),
            memory_hugepage_size_bytes: Some(2_097_152),
            ..Default::default()
        };
        assert!(incoherent.validate().is_err());
        let missing_bool = HypervisorTuning {
            memory_hugepages: None,
            memory_hugepage_size_bytes: Some(2_097_152),
            ..Default::default()
        };
        assert!(missing_bool.validate().is_err());
        let unsupported = HypervisorTuning {
            memory_hugepages: Some(true),
            memory_hugepage_size_bytes: Some(4_194_304),
            ..Default::default()
        };
        assert!(unsupported.validate().is_err());
        let one_gib = HypervisorTuning {
            memory_hugepages: Some(true),
            memory_hugepage_size_bytes: Some(1_073_741_824),
            ..Default::default()
        };
        assert!(one_gib.validate_for_memory(2_147_483_648).is_ok());
        assert!(one_gib.validate_for_memory(2_097_152).is_err());

        let mut definition = VmDefinition {
            balloon: None,
            id: VmId::new("vm-huge").unwrap(),
            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: "test".to_string(),
            boot: BootSpec::new("kernel-ref").unwrap(),
            compute: ComputeSpec::new(2, 4_194_305).unwrap(),
            storage: vec![],
            networks: vec![],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: Some(sized.clone()),
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        };
        assert!(
            definition.validate().is_err(),
            "misaligned memory must fail definition validation"
        );
        definition.compute = ComputeSpec::new(2, 4_194_304).unwrap();
        assert!(definition.validate().is_ok());
    }

    fn media_definition() -> VmDefinition {
        VmDefinition {
            balloon: None,
            id: VmId::new("vm-media").unwrap(),
            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: "test".to_string(),
            boot: BootSpec::new("kernel-ref").unwrap(),
            compute: ComputeSpec::new(2, 1024).unwrap(),
            storage: vec![],
            networks: vec![],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        }
    }

    #[test]
    fn iso_media_and_boot_order_fields_are_additive_and_preserve_old_bytes() {
        let pre = r#"{
            "id": "vm-1",
            "name": "test",
            "boot": { "kernel": "kernel-ref" },
            "compute": { "vcpus": 2, "memory_bytes": 1024 },
            "storage": [],
            "networks": [],
            "requested_power_state": "stopped",
            "observed_power_state": "unknown",
            "resource_version": 1
        }"#;
        let decoded: VmDefinition = serde_json::from_str(pre).unwrap();
        assert!(decoded.media.is_empty());
        assert!(decoded.boot_order.is_empty());
        let encoded = serde_json::to_string(&decoded).unwrap();
        assert!(!encoded.contains("media"), "{encoded}");
        assert!(!encoded.contains("boot_order"), "{encoded}");
        assert_eq!(
            serde_json::from_str::<VmDefinition>(&encoded).unwrap(),
            decoded
        );

        let ref_json = r#"{"attachment_id":"media-a","source_path":"/var/lib/chv/media/a.iso"}"#;
        let attachment: IsoMediaAttachmentRef = serde_json::from_str(ref_json).unwrap();
        assert_eq!(attachment.attachment_id, "media-a");
        // `read_only` is implicit and must not be accepted as an input field.
        assert!(serde_json::from_str::<IsoMediaAttachmentRef>(
            r#"{"attachment_id":"media-a","source_path":"/var/lib/chv/media/a.iso","read_only":true}"#
        )
        .is_err());
        assert!(serde_json::from_str::<IsoMediaAttachmentRef>(
            r#"{"attachment_id":"media-a","source_path":"/var/lib/chv/media/a.iso","bogus":1}"#
        )
        .is_err());
    }

    #[test]
    fn iso_media_source_path_rejects_relative_traversal_control_url_and_backslash() {
        assert!(validate_iso_media_source_path("/var/lib/chv/media/boot.iso", "p").is_ok());
        for bad in [
            "",
            "var/lib/chv/media/boot.iso",
            "file:///var/lib/chv/media/boot.iso",
            "http://example/boot.iso",
            "//server/share/boot.iso",
            "/var/lib/chv/media/",
            "/",
            "/var/lib/chv/../etc/passwd",
            "/var/lib/chv/./boot.iso",
            "/var/lib//chv/boot.iso",
            "/var/lib/chv/boot\\x.iso",
            "/var/lib/chv/boot\n.iso",
            "/var/lib/chv/boot\0.iso",
        ] {
            assert!(
                validate_iso_media_source_path(bad, "p").is_err(),
                "path should be rejected: {bad:?}"
            );
        }
        let too_long = format!("/{}", "a".repeat(MAX_ISO_MEDIA_PATH_BYTES));
        assert!(validate_iso_media_source_path(&too_long, "p").is_err());
    }

    #[test]
    fn vm_definition_validates_iso_media_ids_and_boot_order_references() {
        let mut definition = media_definition();
        let mut firmware = definition.boot.clone();
        firmware.firmware = Some("fw-ref".to_string());
        definition.boot = firmware;
        definition.storage.push(StorageAttachmentRef {
            attachment_id: "disk-0".to_string(),
            storage_ref: "volume-1".to_string(),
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
        definition.media.push(IsoMediaAttachmentRef {
            attachment_id: "media-a".to_string(),
            source_path: "/var/lib/chv/media/a.iso".to_string(),
        });
        definition.boot_order = vec!["media-a".to_string(), "disk-0".to_string()];
        definition.validate().unwrap();

        // Invalid media id/path.
        for media in [
            IsoMediaAttachmentRef {
                attachment_id: "../media".to_string(),
                source_path: "/var/lib/chv/media/a.iso".to_string(),
            },
            IsoMediaAttachmentRef {
                attachment_id: "media-a".to_string(),
                source_path: "relative/a.iso".to_string(),
            },
        ] {
            let mut bad = definition.clone();
            bad.media = vec![media];
            bad.boot_order.clear();
            assert!(bad.validate().is_err());
        }
        // Cross-kind duplicate attachment id.
        let mut collision = definition.clone();
        collision.media[0].attachment_id = "disk-0".to_string();
        collision.boot_order.clear();
        assert!(collision.validate().is_err());
        // Duplicate/unknown boot order ids, including a network id.
        let mut network = definition.clone();
        network.networks.push(NetworkAttachmentRef {
            attachment_id: "nic-0".to_string(),
            network_ref: "net-1".to_string(),
            mac_address: None,
            addressing: None,
            firewall_policy_json: None,
            l2: None,
        });
        let mut network_order = network.clone();
        network_order.boot_order = vec!["nic-0".to_string()];
        assert!(network_order.validate().is_err());
        let mut duplicate_order = definition.clone();
        duplicate_order.boot_order = vec!["media-a".to_string(), "media-a".to_string()];
        assert!(duplicate_order.validate().is_err());
        let mut unknown_order = definition.clone();
        unknown_order.boot_order = vec!["missing".to_string()];
        assert!(unknown_order.validate().is_err());
        let mut unsafe_order = definition.clone();
        unsafe_order.boot_order = vec!["../disk-0".to_string()];
        assert!(unsafe_order.validate().is_err());
        // Direct-kernel refuses non-empty boot order but allows empty clearing.
        let mut direct = definition.clone();
        direct.boot = BootSpec::new("kernel-ref").unwrap();
        direct.boot_order = vec!["media-a".to_string()];
        assert!(direct.validate().is_err());
        direct.boot_order.clear();
        direct.validate().unwrap();
    }

    #[test]
    fn compute_reservation_absent_fields_preserve_historical_bytes_and_unreserved_defaults() {
        let spec = ComputeSpec::new(2, 1024).unwrap();
        assert!(!spec.has_reservation());
        assert_eq!(spec.effective_max_vcpus(), 2);
        assert_eq!(spec.effective_max_memory_bytes(), 1024);
        assert_eq!(spec.reservation_demand().effective_max_vcpus, 2);
        assert_eq!(spec.reservation_demand().effective_max_memory_bytes, 1024);
        assert_eq!(spec.checked_memory_hotplug_headroom_bytes().unwrap(), None);
        assert_eq!(
            serde_json::to_string(&spec).unwrap(),
            r#"{"vcpus":2,"memory_bytes":1024}"#
        );
        let decoded: ComputeSpec =
            serde_json::from_str(r#"{"vcpus":2,"memory_bytes":1024}"#).unwrap();
        assert_eq!(decoded, spec);
        assert!(decoded.same_reservation(&spec));
    }

    #[test]
    fn compute_reservation_rejects_unknown_invalid_bounds_zero_headroom_and_bad_method() {
        for bad in [
            r#"{"vcpus":2,"memory_bytes":1024,"bogus":1}"#,
            r#"{"vcpus":0,"memory_bytes":1024}"#,
            r#"{"vcpus":2,"memory_bytes":0}"#,
            r#"{"vcpus":-1,"memory_bytes":1024}"#,
            r#"{"vcpus":2,"memory_bytes":-1}"#,
            r#"{"vcpus":2,"memory_bytes":1024,"max_vcpus":2}"#,
            r#"{"vcpus":2,"memory_bytes":1024,"max_vcpus":0}"#,
            r#"{"vcpus":2,"memory_bytes":1024,"max_memory_bytes":1024}"#,
            r#"{"vcpus":2,"memory_bytes":1024,"max_memory_bytes":1024,"memory_hotplug_method":"acpi"}"#,
            r#"{"vcpus":2,"memory_bytes":1024,"memory_hotplug_method":"acpi"}"#,
            r#"{"vcpus":2,"memory_bytes":1024,"max_memory_bytes":1024,"memory_hotplug_method":"bogus"}"#,
        ] {
            assert!(
                serde_json::from_str::<ComputeSpec>(bad).is_err(),
                "invalid reservation must be rejected: {bad}"
            );
        }

        let over_vcpu_cap = serde_json::json!({
            "vcpus": 2,
            "memory_bytes": 1024,
            "max_vcpus": MAX_SUPPORTED_VCPUS + 1
        });
        assert!(serde_json::from_value::<ComputeSpec>(over_vcpu_cap).is_err());
        let at_vcpu_cap = serde_json::json!({
            "vcpus": 2,
            "memory_bytes": 1024,
            "max_vcpus": MAX_SUPPORTED_VCPUS
        });
        assert_eq!(
            serde_json::from_value::<ComputeSpec>(at_vcpu_cap)
                .unwrap()
                .effective_max_vcpus(),
            MAX_SUPPORTED_VCPUS
        );
        let over_memory_cap = serde_json::json!({
            "vcpus": 2,
            "memory_bytes": 1024,
            "max_memory_bytes": MAX_SUPPORTED_MEMORY_BYTES + 1
        });
        assert!(serde_json::from_value::<ComputeSpec>(over_memory_cap).is_err());
        let at_memory_cap = serde_json::json!({
            "vcpus": 2,
            "memory_bytes": 1024,
            "max_memory_bytes": MAX_SUPPORTED_MEMORY_BYTES,
            "memory_hotplug_method": "acpi"
        });
        let capped: ComputeSpec = serde_json::from_value(at_memory_cap).unwrap();
        assert_eq!(
            capped.checked_memory_hotplug_headroom_bytes().unwrap(),
            Some(MAX_SUPPORTED_MEMORY_BYTES - 1024)
        );

        let error = ComputeSpec::new_with_reservation(2, 1024, None, None, Some(2), None, None)
            .unwrap_err();
        assert!(
            matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "compute.max_vcpus")
        );
        let error = ComputeSpec::new_with_reservation(
            2,
            1024,
            None,
            None,
            None,
            Some(1024),
            Some(MemoryHotplugMethod::Acpi),
        )
        .unwrap_err();
        assert!(
            matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "compute.max_memory_bytes")
        );

        // Checked headroom rejects underflow and zero headroom even if a
        // caller bypasses the constructor's validation.
        let underflowed = ComputeSpec {
            vcpus: 2,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            max_vcpus: None,
            max_memory_bytes: Some(512),
            memory_hotplug_method: Some(MemoryHotplugMethod::Acpi),
        };
        assert!(underflowed.checked_memory_hotplug_headroom_bytes().is_err());
        let zero_headroom = ComputeSpec {
            max_memory_bytes: Some(1024),
            ..underflowed
        };
        assert!(zero_headroom
            .checked_memory_hotplug_headroom_bytes()
            .is_err());
    }

    #[test]
    fn compute_reservation_canonicalizes_omitted_method_and_rejects_virtio_mem() {
        let omitted: ComputeSpec =
            serde_json::from_str(r#"{"vcpus":2,"memory_bytes":1024,"max_memory_bytes":2048}"#)
                .unwrap();
        assert_eq!(
            omitted.memory_hotplug_method,
            Some(MemoryHotplugMethod::Acpi)
        );
        assert_eq!(
            omitted.checked_memory_hotplug_headroom_bytes().unwrap(),
            Some(1024)
        );
        let encoded = serde_json::to_value(&omitted).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({
                "vcpus": 2,
                "memory_bytes": 1024,
                "max_memory_bytes": 2048,
                "memory_hotplug_method": "acpi"
            })
        );
        assert_eq!(
            serde_json::from_value::<ComputeSpec>(encoded).unwrap(),
            omitted
        );
        let explicit = ComputeSpec::new_with_reservation(
            2,
            1024,
            None,
            None,
            Some(4),
            Some(2048),
            Some(MemoryHotplugMethod::Acpi),
        )
        .unwrap();
        assert!(explicit.has_reservation());
        assert_eq!(explicit.effective_max_vcpus(), 4);
        assert_eq!(explicit.effective_max_memory_bytes(), 2048);
        assert!(!explicit.same_reservation(&omitted));
        assert_eq!(MemoryHotplugMethod::Acpi.as_str(), "acpi");
        assert_eq!(
            MemoryHotplugMethod::Acpi.cloud_hypervisor_spelling(),
            "Acpi"
        );
        assert_eq!(MemoryHotplugMethod::VirtioMem.as_str(), "virtio-mem");
        assert_eq!(
            MemoryHotplugMethod::VirtioMem.cloud_hypervisor_spelling(),
            "VirtioMem"
        );
        assert!(MemoryHotplugMethod::Acpi.is_supported());
        assert!(!MemoryHotplugMethod::VirtioMem.is_supported());

        let error = serde_json::from_str::<ComputeSpec>(
            r#"{"vcpus":2,"memory_bytes":1024,"max_memory_bytes":2048,"memory_hotplug_method":"virtio-mem"}"#,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED),
            "virtio-mem must carry the stable unsupported code: {error}"
        );
        let direct = ComputeSpec::new_with_reservation(
            2,
            1024,
            None,
            None,
            None,
            Some(2048),
            Some(MemoryHotplugMethod::VirtioMem),
        )
        .unwrap_err();
        assert!(matches!(
            direct,
            ChvError::Precondition { ref code, .. }
                if code == COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED
        ));
        // `virtio-mem` is recognized before zero-headroom coherence errors.
        let virtio_zero_headroom = serde_json::from_str::<ComputeSpec>(
            r#"{"vcpus":2,"memory_bytes":1024,"max_memory_bytes":1024,"memory_hotplug_method":"virtio-mem"}"#,
        )
        .unwrap_err();
        assert!(virtio_zero_headroom
            .to_string()
            .contains(COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED));
    }

    #[test]
    fn compute_reservation_topology_coherence_uses_effective_ceiling() {
        let topology = CpuTopology {
            threads_per_core: 1,
            cores_per_die: 4,
            dies_per_package: 1,
            packages: 1,
        };
        let reserved =
            ComputeSpec::new_with_reservation(2, 1024, Some(topology), None, Some(4), None, None)
                .unwrap();
        assert_eq!(reserved.effective_max_vcpus(), 4);

        // The same topology cannot fit an unreserved current boot count.
        let unreserved =
            ComputeSpec::new_with_placement(2, 1024, Some(topology), None).unwrap_err();
        assert!(matches!(
            unreserved,
            ChvError::InvalidArgument { ref field, .. } if field == "compute.topology"
        ));
        // Nor a ceiling that disagrees with the topology product.
        let wrong_ceiling =
            ComputeSpec::new_with_reservation(2, 1024, None, None, Some(3), None, None);
        assert!(wrong_ceiling.is_ok());
        let mismatch_topology =
            ComputeSpec::new_with_reservation(2, 1024, Some(topology), None, Some(3), None, None);
        assert!(mismatch_topology.is_err());
    }

    #[test]
    fn compute_reservation_demand_projection_charges_maxima_and_checks_overflow() {
        let reserved = ComputeSpec::new_with_reservation(
            2,
            1024,
            None,
            None,
            Some(8),
            Some(8192),
            Some(MemoryHotplugMethod::Acpi),
        )
        .unwrap();
        let demand = reserved.reservation_demand();
        assert_eq!(
            demand,
            ComputeReservationDemand {
                effective_max_vcpus: 8,
                effective_max_memory_bytes: 8192,
            }
        );
        assert_eq!(demand.to_placement_i64().unwrap(), (8, 8192));
        assert_eq!(
            project_compute_reservation_demand(2, 1024, Some(8), Some(8192)),
            demand
        );
        assert_eq!(demand.to_placement_i64().unwrap(), (8, 8192));
        assert_eq!(
            project_placement_compute_demand(2, 1024, Some(8), Some(8192)).unwrap(),
            (8, 8192)
        );
        assert_eq!(
            project_compute_reservation_demand(2, 1024, None, None),
            ComputeReservationDemand {
                effective_max_vcpus: 2,
                effective_max_memory_bytes: 1024,
            }
        );
        assert_eq!(
            project_placement_compute_demand(2, 1024, None, None).unwrap(),
            (2, 1024)
        );
        // Non-positive inputs preserve the placement validator's refusal path.
        assert_eq!(
            project_placement_compute_demand(-1, 1024, None, None).unwrap(),
            (-1, 1024)
        );
        let overflow = ComputeReservationDemand {
            effective_max_vcpus: 8,
            effective_max_memory_bytes: u64::MAX,
        };
        let error = overflow.to_placement_i64().unwrap_err();
        assert!(
            matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "compute.max_memory_bytes")
        );
        let conversion_overflow =
            project_placement_compute_demand(i64::from(u32::MAX) + 1, 1024, None, None)
                .unwrap_err();
        assert!(
            matches!(conversion_overflow, ChvError::InvalidArgument { ref field, .. } if field == "compute.vcpus")
        );
        assert_eq!(
            COMPUTE_RESERVATION_JSON_FIELDS,
            ["max_vcpus", "max_memory_bytes", "memory_hotplug_method"]
        );
        assert!(json_has_compute_reservation_fields(
            &serde_json::json!({"max_vcpus": null})
        ));
        assert!(json_has_compute_reservation_fields(
            &serde_json::json!({"memory_hotplug_method": "bogus"})
        ));
        assert!(!json_has_compute_reservation_fields(
            &serde_json::json!({"cpu_count": 4})
        ));
        assert!(json_bytes_have_compute_reservation_fields(
            br#"{"max_memory_bytes":2048}"#
        ));
        assert!(!json_bytes_have_compute_reservation_fields(b"{not-json"));
    }

    #[test]
    fn reserved_definition_is_refused_for_cross_host_migration() {
        let definition = VmDefinition {
            id: VmId::new("vm-reserved-migration").unwrap(),
            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: "reserved-migration".to_string(),
            boot: BootSpec::new("kernel-ref").unwrap(),
            compute: ComputeSpec::new_with_reservation(
                2,
                1024,
                None,
                None,
                Some(4),
                Some(2048),
                Some(MemoryHotplugMethod::Acpi),
            )
            .unwrap(),
            storage: vec![],
            networks: vec![],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            balloon: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        };
        let error = validate_migration_definition(&definition, "local").unwrap_err();
        assert!(
            matches!(
                error,
                ChvError::Precondition { ref code, .. }
                    if code == COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED
            ),
            "reservation-bearing migration must refuse typed: {error:?}"
        );
    }
    #[test]
    fn b4_2_live_compute_progress_and_result_validation_and_pending_predicate() {
        use serde_json::json;
        let progress = LiveComputeProgressEvent {
            schema_version: 1,
            dimension: LiveComputeDimension::Cpu,
            phase: LiveComputeProgressPhase::Send,
            target: 8,
            observed: 4,
            attempt: 1,
            error_code: None,
            reason: None,
        };
        let value = serde_json::to_value(&progress).unwrap();
        assert_eq!(
            LiveComputeEvent::parse(LIVE_COMPUTE_PROGRESS_KIND, &value).unwrap(),
            Some(LiveComputeEvent::Progress(progress.clone()))
        );
        assert!(live_compute_event_keeps_pending(
            LIVE_COMPUTE_PROGRESS_KIND,
            &value
        ));
        let verified = LiveComputeProgressEvent {
            phase: LiveComputeProgressPhase::Verified,
            observed: 8,
            ..progress.clone()
        };
        assert!(LiveComputeEvent::parse(
            LIVE_COMPUTE_PROGRESS_KIND,
            &serde_json::to_value(&verified).unwrap()
        )
        .is_ok());
        let ambiguous = LiveComputeProgressEvent {
            phase: LiveComputeProgressPhase::Ambiguous,
            ..progress.clone()
        };
        assert!(live_compute_event_keeps_pending(
            LIVE_COMPUTE_PROGRESS_KIND,
            &serde_json::to_value(&ambiguous).unwrap()
        ));

        // Malformed, unknown kind, wrong schema, incoherent phases, and
        // unknown fields all fail closed and remain pending.
        for bad in [
            json!({"schema_version": 1, "dimension": "cpu", "phase": "send",
                   "target": 8, "observed": 8, "attempt": 1}),
            json!({"schema_version": 1, "dimension": "cpu", "phase": "verified",
                   "target": 8, "observed": 4, "attempt": 1}),
            json!({"schema_version": 1, "dimension": "cpu", "phase": "partial",
                   "target": 8, "observed": 4, "attempt": 1}),
            json!({"schema_version": 2, "dimension": "cpu", "phase": "send",
                   "target": 8, "observed": 4, "attempt": 1}),
            json!({"schema_version": 1, "dimension": "cpu", "phase": "send",
                   "target": 8, "observed": 4, "attempt": 1, "secret": "x"}),
            json!({"schema_version": 1, "dimension": "cpu", "phase": "send",
                   "target": 8, "observed": 4, "attempt": 1,
                   "reason": "/host/path"}),
        ] {
            assert!(LiveComputeEvent::parse(LIVE_COMPUTE_PROGRESS_KIND, &bad).is_err());
            assert!(live_compute_event_keeps_pending(
                LIVE_COMPUTE_PROGRESS_KIND,
                &bad
            ));
        }
        assert!(LiveComputeEvent::parse("operation.live_compute.unknown", &value).is_err());
        assert!(live_compute_event_keeps_pending(
            "operation.live_compute.unknown",
            &value
        ));
        assert!(!live_compute_event_keeps_pending("unrelated.kind", &value));

        let partial = LiveComputeResultEvent {
            schema_version: 1,
            phase: LiveComputeResultPhase::Partial,
            confirmed_dimensions: vec![LiveComputeDimension::Cpu],
            targets: LiveComputeResultTargets {
                cpu: Some(8),
                memory: Some(4096),
            },
            attempt: 1,
            error_code: Some("LIVE_COMPUTE_UPDATE_PARTIAL".to_string()),
            reason: Some("memory dimension remains pending".to_string()),
        };
        let partial_value = serde_json::to_value(&partial).unwrap();
        assert!(LiveComputeEvent::parse(LIVE_COMPUTE_RESULT_KIND, &partial_value).is_ok());
        assert!(live_compute_event_keeps_pending(
            LIVE_COMPUTE_RESULT_KIND,
            &partial_value
        ));
        let converged = LiveComputeResultEvent {
            phase: LiveComputeResultPhase::Converged,
            confirmed_dimensions: vec![LiveComputeDimension::Cpu, LiveComputeDimension::Memory],
            error_code: None,
            reason: None,
            ..partial.clone()
        };
        let converged_value = serde_json::to_value(&converged).unwrap();
        assert!(LiveComputeEvent::parse(LIVE_COMPUTE_RESULT_KIND, &converged_value).is_ok());
        assert!(!live_compute_event_keeps_pending(
            LIVE_COMPUTE_RESULT_KIND,
            &converged_value
        ));
        // Premature converged missing both confirmed dimensions is rejected.
        let premature = LiveComputeResultEvent {
            phase: LiveComputeResultPhase::Converged,
            confirmed_dimensions: vec![LiveComputeDimension::Cpu],
            ..converged.clone()
        };
        assert!(LiveComputeEvent::parse(
            LIVE_COMPUTE_RESULT_KIND,
            &serde_json::to_value(&premature).unwrap()
        )
        .is_err());

        // Deterministic IDs ignore confirmed-dimension input order.
        let cpu = live_compute_progress_event_id(
            "op-1",
            LiveComputeDimension::Cpu,
            LiveComputeProgressPhase::Send,
            8,
            4,
            1,
        );
        assert_eq!(
            cpu,
            "op-1:live-compute:progress:cpu:send:target=8:observed=4:attempt=1"
        );
        assert_eq!(
            live_compute_result_event_id(
                "op-1",
                LiveComputeResultPhase::Converged,
                &[LiveComputeDimension::Cpu, LiveComputeDimension::Memory],
                &converged.targets,
                1
            ),
            live_compute_result_event_id(
                "op-1",
                LiveComputeResultPhase::Converged,
                &[LiveComputeDimension::Memory, LiveComputeDimension::Cpu],
                &converged.targets,
                1
            )
        );
        assert_ne!(
            cpu,
            live_compute_progress_event_id(
                "op-1",
                LiveComputeDimension::Cpu,
                LiveComputeProgressPhase::Send,
                8,
                4,
                2
            )
        );

        // Aggregate sequence: verified progress + converged is non-pending;
        // unresolved progress, malformed event, or event after terminal keeps pending.
        let verified_value = serde_json::to_value(&verified).unwrap();
        let memory_verified = LiveComputeProgressEvent {
            dimension: LiveComputeDimension::Memory,
            phase: LiveComputeProgressPhase::Verified,
            target: 4096,
            observed: 4096,
            ..verified.clone()
        };
        let memory_value = serde_json::to_value(&memory_verified).unwrap();
        let complete = vec![
            (LIVE_COMPUTE_PROGRESS_KIND.to_string(), value.clone()),
            (
                LIVE_COMPUTE_PROGRESS_KIND.to_string(),
                verified_value.clone(),
            ),
            (LIVE_COMPUTE_PROGRESS_KIND.to_string(), memory_value.clone()),
            (
                LIVE_COMPUTE_RESULT_KIND.to_string(),
                converged_value.clone(),
            ),
        ];
        assert!(!live_compute_event_sequence_keeps_pending(&complete));
        let incomplete = vec![
            (LIVE_COMPUTE_PROGRESS_KIND.to_string(), value.clone()),
            (
                LIVE_COMPUTE_RESULT_KIND.to_string(),
                converged_value.clone(),
            ),
        ];
        assert!(live_compute_event_sequence_keeps_pending(&incomplete));
        let malformed = vec![
            (
                LIVE_COMPUTE_PROGRESS_KIND.to_string(),
                serde_json::json!({"bad": true}),
            ),
            (
                LIVE_COMPUTE_PROGRESS_KIND.to_string(),
                verified_value.clone(),
            ),
            (LIVE_COMPUTE_PROGRESS_KIND.to_string(), memory_value.clone()),
            (
                LIVE_COMPUTE_RESULT_KIND.to_string(),
                converged_value.clone(),
            ),
        ];
        assert!(live_compute_event_sequence_keeps_pending(&malformed));
        let reopened = vec![
            (LIVE_COMPUTE_PROGRESS_KIND.to_string(), verified_value),
            (LIVE_COMPUTE_PROGRESS_KIND.to_string(), memory_value),
            (
                LIVE_COMPUTE_RESULT_KIND.to_string(),
                converged_value.clone(),
            ),
            (LIVE_COMPUTE_PROGRESS_KIND.to_string(), value),
        ];
        assert!(live_compute_event_sequence_keeps_pending(&reopened));
        let after_partial_then_converged = vec![
            (LIVE_COMPUTE_RESULT_KIND.to_string(), partial_value),
            (LIVE_COMPUTE_RESULT_KIND.to_string(), converged_value),
        ];
        // A later validated converged result can close an earlier partial when
        // a retry confirmed both dimensions with no unresolved send markers.
        assert!(!live_compute_event_sequence_keeps_pending(
            &after_partial_then_converged
        ));
    }

    #[test]
    fn b4_2_live_transition_enforces_reservation_growth_acpi_and_headroom() {
        let current = ComputeSpec::new_with_reservation(
            4,
            2048,
            None,
            None,
            Some(8),
            Some(8192),
            Some(MemoryHotplugMethod::Acpi),
        )
        .unwrap();
        let growth = ComputeSpec::new_with_reservation(
            6,
            4096,
            None,
            None,
            Some(8),
            Some(8192),
            Some(MemoryHotplugMethod::Acpi),
        )
        .unwrap();
        validate_live_compute_transition(&current, &growth).unwrap();
        // Same values are an idempotent no-op transition at this layer.
        validate_live_compute_transition(&current, &current).unwrap();

        let code_of = |target: &ComputeSpec| -> String {
            match validate_live_compute_transition(&current, target) {
                Err(ChvError::Precondition { code, .. }) => code,
                other => panic!("expected typed precondition, got {other:?}"),
            }
        };
        let unreserved = ComputeSpec::new(6, 4096).unwrap();
        assert_eq!(
            code_of(&unreserved),
            LIVE_COMPUTE_UPDATE_RESERVATION_REQUIRED
        );
        let mismatch = ComputeSpec::new_with_reservation(
            6,
            4096,
            None,
            None,
            Some(9),
            Some(8192),
            Some(MemoryHotplugMethod::Acpi),
        )
        .unwrap();
        assert_eq!(code_of(&mismatch), LIVE_COMPUTE_UPDATE_RESERVATION_MISMATCH);
        let shrink_cpu = ComputeSpec::new_with_reservation(
            2,
            4096,
            None,
            None,
            Some(8),
            Some(8192),
            Some(MemoryHotplugMethod::Acpi),
        )
        .unwrap();
        assert_eq!(code_of(&shrink_cpu), LIVE_COMPUTE_UPDATE_SHRINK_UNSUPPORTED);
        let shrink_memory = ComputeSpec::new_with_reservation(
            6,
            1024,
            None,
            None,
            Some(8),
            Some(8192),
            Some(MemoryHotplugMethod::Acpi),
        )
        .unwrap();
        assert_eq!(
            code_of(&shrink_memory),
            LIVE_COMPUTE_UPDATE_SHRINK_UNSUPPORTED
        );
        for target in [
            ComputeSpec {
                vcpus: 8,
                ..growth.clone()
            },
            ComputeSpec {
                memory_bytes: 8192,
                ..growth.clone()
            },
        ] {
            assert_eq!(code_of(&target), LIVE_COMPUTE_UPDATE_OUT_OF_RESERVATION);
        }
        let current_virtio = ComputeSpec {
            memory_hotplug_method: Some(MemoryHotplugMethod::VirtioMem),
            ..current.clone()
        };
        let virtio_mem = ComputeSpec {
            memory_hotplug_method: Some(MemoryHotplugMethod::VirtioMem),
            ..growth.clone()
        };
        let error = validate_live_compute_transition(&current_virtio, &virtio_mem).unwrap_err();
        assert!(
            matches!(error, ChvError::Precondition { ref code, .. }
                if code == LIVE_COMPUTE_UPDATE_METHOD_UNSUPPORTED),
            "{error:?}"
        );
        // Memory growth without explicit ACPI is refused.
        let current_no_method = ComputeSpec {
            memory_hotplug_method: None,
            ..current.clone()
        };
        let growth_no_method = ComputeSpec {
            memory_hotplug_method: None,
            ..growth.clone()
        };
        let error =
            validate_live_compute_transition(&current_no_method, &growth_no_method).unwrap_err();
        assert!(matches!(error, ChvError::Precondition { ref code, .. }
                if code == LIVE_COMPUTE_UPDATE_METHOD_UNSUPPORTED));
    }
}
