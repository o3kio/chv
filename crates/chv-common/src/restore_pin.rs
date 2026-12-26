//! Durable OnDemand restore pin store shared by the runtime adapter and the
//! BFF snapshot-delete guard.
//!
//! An active `memory_restore_mode=OnDemand` restore needs the snapshot backing
//! file to remain available and unmodified while the guest runs. The runtime
//! writes a strict pin record inside the VM runtime directory before issuing
//! the restore; the BFF refuses snapshot deletion while a matching pin is
//! active and fails closed on malformed/unreadable pin state.

use crate::restore_options::MemoryRestoreMode;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// Pin file name inside `{runtime_dir}/vms/{vm_id}`.
pub const RESTORE_PIN_FILE: &str = "ondemand-restore-pin.json";
/// Current strict pin schema version.
pub const RESTORE_PIN_SCHEMA_VERSION: u32 = 1;
/// Maximum accepted pin file size.
pub const MAX_RESTORE_PIN_BYTES: u64 = 64 * 1024;
const MAX_PIN_PATH_BYTES: usize = 4096;

/// Snapshot artifact file names fingerprinted by the pin.
pub const PIN_SNAPSHOT_ARTIFACTS: [&str; 3] = ["config.json", "state.json", "memory-ranges"];

/// One content fingerprint for a snapshot artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotFileFingerprint {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// Durable pin proving an active OnDemand restore depends on a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestorePin {
    pub schema_version: u32,
    pub memory_restore_mode: MemoryRestoreMode,
    pub canonical_snapshot_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staging_snapshot_path: Option<String>,
    #[serde(default)]
    pub canonical_artifacts: Vec<SnapshotFileFingerprint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub staging_artifacts: Vec<SnapshotFileFingerprint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestorePinError {
    Io(String),
    Invalid(String),
}

impl fmt::Display for RestorePinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(reason) => write!(f, "restore pin I/O error: {reason}"),
            Self::Invalid(reason) => write!(f, "invalid restore pin: {reason}"),
        }
    }
}

impl std::error::Error for RestorePinError {}

/// Validate an absolute clean pin snapshot path.
pub fn validate_pin_path(path: &str, field: &str) -> Result<(), RestorePinError> {
    if path.is_empty() {
        return Err(RestorePinError::Invalid(format!(
            "{field} must not be empty"
        )));
    }
    if path.len() > MAX_PIN_PATH_BYTES {
        return Err(RestorePinError::Invalid(format!("{field} is too long")));
    }
    if path.contains('\0') {
        return Err(RestorePinError::Invalid(format!(
            "{field} must not contain NUL"
        )));
    }
    if path.contains('\\') {
        return Err(RestorePinError::Invalid(format!(
            "{field} must not contain backslash separators"
        )));
    }
    if path.ends_with('/') {
        return Err(RestorePinError::Invalid(format!(
            "{field} must not end with a slash"
        )));
    }
    let parsed = Path::new(path);
    if !parsed.is_absolute() {
        return Err(RestorePinError::Invalid(format!(
            "{field} must be absolute"
        )));
    }
    let mut normal = 0usize;
    for segment in path.split('/').enumerate() {
        if segment.0 == 0 && segment.1.is_empty() {
            continue;
        }
        if segment.1.is_empty() || segment.1 == "." || segment.1 == ".." {
            return Err(RestorePinError::Invalid(format!(
                "{field} contains an invalid path component"
            )));
        }
    }
    for component in parsed.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => {
                let Some(part) = part.to_str() else {
                    return Err(RestorePinError::Invalid(format!(
                        "{field} must be valid UTF-8"
                    )));
                };
                if part.is_empty() || part == "." || part == ".." {
                    return Err(RestorePinError::Invalid(format!(
                        "{field} contains an invalid path component"
                    )));
                }
                normal += 1;
            }
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(RestorePinError::Invalid(format!(
                    "{field} contains a traversal or prefix component"
                )));
            }
        }
    }
    if normal == 0 {
        return Err(RestorePinError::Invalid(format!(
            "{field} must name a snapshot path"
        )));
    }
    Ok(())
}

fn validate_artifact_fingerprints(
    fingerprints: &[SnapshotFileFingerprint],
    field: &str,
) -> Result<(), RestorePinError> {
    if fingerprints.len() != PIN_SNAPSHOT_ARTIFACTS.len() {
        return Err(RestorePinError::Invalid(format!(
            "{field} must contain exactly {} artifact fingerprints",
            PIN_SNAPSHOT_ARTIFACTS.len()
        )));
    }
    for name in PIN_SNAPSHOT_ARTIFACTS {
        let Some(fingerprint) = fingerprints.iter().find(|entry| entry.name == name) else {
            return Err(RestorePinError::Invalid(format!(
                "{field} is missing fingerprint for {name}"
            )));
        };
        if fingerprint.sha256.len() != 64
            || !fingerprint
                .sha256
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(RestorePinError::Invalid(format!(
                "{field} fingerprint for {name} is not a lowercase sha256 hex digest"
            )));
        }
    }
    Ok(())
}

impl RestorePin {
    /// Strictly validate this pin record.
    pub fn validate(&self) -> Result<(), RestorePinError> {
        if self.schema_version != RESTORE_PIN_SCHEMA_VERSION {
            return Err(RestorePinError::Invalid(format!(
                "unsupported restore pin schema_version {} (expected {})",
                self.schema_version, RESTORE_PIN_SCHEMA_VERSION
            )));
        }
        if self.memory_restore_mode != MemoryRestoreMode::OnDemand {
            return Err(RestorePinError::Invalid(
                "restore pin memory_restore_mode must be OnDemand".to_string(),
            ));
        }
        validate_pin_path(&self.canonical_snapshot_path, "canonical_snapshot_path")?;
        validate_artifact_fingerprints(&self.canonical_artifacts, "canonical_artifacts")?;
        match &self.staging_snapshot_path {
            Some(staging) => {
                validate_pin_path(staging, "staging_snapshot_path")?;
                validate_artifact_fingerprints(&self.staging_artifacts, "staging_artifacts")?;
            }
            None => {
                if !self.staging_artifacts.is_empty() {
                    return Err(RestorePinError::Invalid(
                        "staging_artifacts must be empty without staging_snapshot_path".to_string(),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Parse and validate strict pin JSON bytes.
pub fn parse_restore_pin_bytes(bytes: &[u8]) -> Result<RestorePin, RestorePinError> {
    if bytes.is_empty() {
        return Err(RestorePinError::Invalid(
            "restore pin file is empty".to_string(),
        ));
    }
    let pin: RestorePin = serde_json::from_slice(bytes).map_err(|error| {
        RestorePinError::Invalid(format!("malformed restore pin JSON: {error}"))
    })?;
    pin.validate()?;
    Ok(pin)
}

/// Confined-ish shared read of `{runtime_dir}/vms/{vm_id}/ondemand-restore-pin.json`.
///
/// Missing runtime/vm directory or missing pin is `Ok(None)`. Symlinked
/// ancestors/leaf, non-regular files, oversized content, malformed JSON, and
/// invalid pin records are all errors so callers fail closed.
pub fn read_restore_pin(
    runtime_dir: &Path,
    vm_id: &str,
) -> Result<Option<RestorePin>, RestorePinError> {
    if !crate::is_safe_id(vm_id) {
        return Err(RestorePinError::Invalid("unsafe vm_id".to_string()));
    }
    let components = [
        runtime_dir.to_path_buf(),
        runtime_dir.join("vms"),
        runtime_dir.join("vms").join(vm_id),
        runtime_dir.join("vms").join(vm_id).join(RESTORE_PIN_FILE),
    ];
    for (index, path) in components.iter().enumerate() {
        let metadata = match std::fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(RestorePinError::Io(format!(
                    "cannot inspect {}: {error}",
                    path.display()
                )))
            }
        };
        if metadata.file_type().is_symlink() {
            return Err(RestorePinError::Invalid(format!(
                "{} must not be a symlink",
                path.display()
            )));
        }
        let is_last = index == components.len() - 1;
        if is_last {
            if !metadata.file_type().is_file() {
                return Err(RestorePinError::Invalid(
                    "restore pin path is not a regular file".to_string(),
                ));
            }
        } else if !metadata.file_type().is_dir() {
            return Err(RestorePinError::Invalid(format!(
                "{} must be a real directory",
                path.display()
            )));
        }
    }
    let pin_path = &components[3];
    let metadata = std::fs::symlink_metadata(pin_path).map_err(|error| {
        RestorePinError::Io(format!("cannot inspect {}: {error}", pin_path.display()))
    })?;
    if metadata.len() > MAX_RESTORE_PIN_BYTES {
        return Err(RestorePinError::Invalid(
            "restore pin file exceeds size limit".to_string(),
        ));
    }
    let bytes = std::fs::read(pin_path).map_err(|error| {
        RestorePinError::Io(format!("cannot read {}: {error}", pin_path.display()))
    })?;
    if bytes.len() as u64 > MAX_RESTORE_PIN_BYTES {
        return Err(RestorePinError::Invalid(
            "restore pin file exceeds size limit".to_string(),
        ));
    }
    parse_restore_pin_bytes(&bytes).map(Some)
}

/// Lexically clean an absolute path (no filesystem resolution).
pub fn normalize_absolute_path(path: &Path) -> Option<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        return None;
    };
    let mut out = PathBuf::from("/");
    for component in absolute.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(part) => out.push(part),
            Component::ParentDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// Resolve a stored snapshot path the same way the BFF/runtime path uses it:
/// absolute paths stay absolute; relative paths are rooted at `runtime_dir`.
pub fn canonical_pin_snapshot_path(runtime_dir: &Path, snapshot_path: &str) -> Option<PathBuf> {
    let parsed = Path::new(snapshot_path);
    let candidate = if parsed.is_absolute() {
        parsed.to_path_buf()
    } else {
        runtime_dir.join(parsed)
    };
    normalize_absolute_path(&candidate)
}

/// True when `pin` protects the snapshot artifact identified by
/// `(runtime_dir, vm_id, snapshot_path)` from deletion.
pub fn pin_protects_snapshot(
    pin: &RestorePin,
    runtime_dir: &Path,
    vm_id: &str,
    snapshot_path: &str,
) -> Result<bool, RestorePinError> {
    let Some(target) = canonical_pin_snapshot_path(runtime_dir, snapshot_path) else {
        return Err(RestorePinError::Invalid(
            "snapshot path cannot be normalized for restore pin comparison".to_string(),
        ));
    };
    let _ = vm_id;
    let pin_path = normalize_absolute_path(Path::new(&pin.canonical_snapshot_path))
        .ok_or_else(|| RestorePinError::Invalid("pin canonical path is invalid".to_string()))?;
    if target == pin_path {
        return Ok(true);
    }
    if let (Ok(left), Ok(right)) = (
        std::fs::canonicalize(&target),
        std::fs::canonicalize(&pin_path),
    ) {
        if left == right {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fingerprint(name: &str) -> SnapshotFileFingerprint {
        SnapshotFileFingerprint {
            name: name.to_string(),
            size: 0,
            sha256: "0".repeat(64),
        }
    }

    fn valid_pin(canonical: &str) -> RestorePin {
        RestorePin {
            schema_version: RESTORE_PIN_SCHEMA_VERSION,
            memory_restore_mode: MemoryRestoreMode::OnDemand,
            canonical_snapshot_path: canonical.to_string(),
            staging_snapshot_path: None,
            canonical_artifacts: PIN_SNAPSHOT_ARTIFACTS
                .iter()
                .map(|name| fingerprint(name))
                .collect(),
            staging_artifacts: Vec::new(),
        }
    }

    #[test]
    fn pin_roundtrip_and_strict_validation() {
        let pin = valid_pin("/runtime/vms/vm-1/snapshots/snap-1");
        pin.validate().unwrap();
        let bytes = serde_json::to_vec(&pin).unwrap();
        assert_eq!(parse_restore_pin_bytes(&bytes).unwrap(), pin);

        let mut bad = pin.clone();
        bad.memory_restore_mode = MemoryRestoreMode::Copy;
        assert!(bad.validate().is_err());

        let mut bad = pin.clone();
        bad.canonical_artifacts.pop();
        assert!(bad.validate().is_err());

        let mut bad = pin.clone();
        bad.canonical_artifacts[0].sha256 = "z".repeat(64);
        assert!(bad.validate().is_err());

        let mut unknown = serde_json::to_value(&pin).unwrap();
        unknown["extra"] = serde_json::json!(1);
        assert!(parse_restore_pin_bytes(&serde_json::to_vec(&unknown).unwrap()).is_err());
    }

    fn temp_root(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "chv-common-restore-pin-{label}-{}-{}",
            std::process::id(),
            crate::gen_short_id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn read_pin_missing_vm_is_none_and_symlink_fails_closed() {
        let dir = temp_root("read");
        assert_eq!(read_restore_pin(&dir, "vm-1").unwrap(), None);

        let vm_dir = dir.join("vms").join("vm-1");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let pin = valid_pin(&dir.join("vms/vm-1/snapshots/snap-1").to_string_lossy());
        std::fs::write(
            vm_dir.join(RESTORE_PIN_FILE),
            serde_json::to_vec(&pin).unwrap(),
        )
        .unwrap();
        assert_eq!(read_restore_pin(&dir, "vm-1").unwrap(), Some(pin));

        let link_dir = dir.join("vms").join("vm-2");
        std::os::unix::fs::symlink(&vm_dir, &link_dir).unwrap();
        assert!(read_restore_pin(&dir, "vm-2").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pin_protects_matching_canonical_snapshot_only() {
        let runtime = temp_root("protect");
        let snap = runtime.join("vms/vm-1/snapshots/snap-1");
        let pin = valid_pin(&snap.to_string_lossy());
        assert!(pin_protects_snapshot(&pin, &runtime, "vm-1", &snap.to_string_lossy()).unwrap());
        assert!(!pin_protects_snapshot(
            &pin,
            &runtime,
            "vm-1",
            &runtime.join("vms/vm-1/snapshots/snap-2").to_string_lossy()
        )
        .unwrap());
        let _ = std::fs::remove_dir_all(&runtime);
    }
}
