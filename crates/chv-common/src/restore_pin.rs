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
use std::fs::File;
use std::io::Read as _;
use std::os::fd::AsRawFd;
use std::path::{Component, Path, PathBuf};

/// Pin file name inside `{runtime_dir}/vms/{vm_id}`.
pub const RESTORE_PIN_FILE: &str = "ondemand-restore-pin.json";
/// Sidecar lock file shared by the runtime restore pin/staging critical
/// section and the BFF snapshot-delete guard.
pub const RESTORE_GUARD_LOCK_FILE: &str = ".restore-guard.lock";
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

// Minimal Linux libc surface for confined no-follow open/read and flock.
// `chv-common` intentionally has no direct libc/nix dependency (adding one
// would change the pinned workspace dependency graph); the constants below
// are the Linux asm-generic values used by all supported CHV targets.
mod confined_ffi {
    use std::ffi::CString;
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, RawFd};
    use std::os::raw::{c_char, c_int};
    use std::path::{Component, Path};

    pub(super) const O_RDONLY: c_int = 0;
    pub(super) const O_RDWR: c_int = 2;
    pub(super) const O_CREAT: c_int = 0o100;
    pub(super) const O_NONBLOCK: c_int = 0o4000;
    pub(super) const O_NOFOLLOW: c_int = 0o400000;
    pub(super) const O_DIRECTORY: c_int = 0o200000;
    pub(super) const O_CLOEXEC: c_int = 0o2000000;
    const ENOENT: i32 = 2;
    const ELOOP: i32 = 40;

    extern "C" {
        fn open(path: *const c_char, flags: c_int, ...) -> c_int;
        fn openat(dirfd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    }

    pub(super) enum OpenError {
        NotFound,
        Invalid(String),
        Io(String),
    }

    fn cstring_name(name: &str) -> Result<CString, OpenError> {
        CString::new(name)
            .map_err(|_| OpenError::Invalid("path component contains NUL".to_string()))
    }

    fn open_root_or_cwd(absolute: bool) -> Result<File, OpenError> {
        let base: &'static std::ffi::CStr = if absolute { c"/" } else { c"." };
        // SAFETY: `base` is a valid NUL-terminated C string literal for the
        // duration of the call; `open` returns a fresh owned descriptor.
        let fd = unsafe {
            open(
                base.as_ptr(),
                O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return Err(OpenError::Io(io::Error::last_os_error().to_string()));
        }
        // SAFETY: `open` returned a fresh owned descriptor transferred once.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn openat_dir_child(parent: RawFd, name: &str) -> Result<File, OpenError> {
        let cname = cstring_name(name)?;
        // SAFETY: `parent` is a live directory fd and `cname` is a
        // NUL-terminated name valid for this call; `openat` returns a fresh
        // owned descriptor.
        let fd = unsafe {
            openat(
                parent,
                cname.as_ptr(),
                O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                Some(ENOENT) => OpenError::NotFound,
                Some(ELOOP) => OpenError::Invalid(format!("{name:?} must not be a symlink")),
                _ if error.kind() == io::ErrorKind::NotADirectory => {
                    OpenError::Invalid(format!("{name:?} must be a real directory"))
                }
                _ => OpenError::Io(format!("cannot open {name:?}: {error}")),
            });
        }
        // SAFETY: `openat` returned a fresh owned descriptor transferred once.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    /// Open `path` component-by-component from `/` (absolute) or the current
    /// directory (relative) with `O_DIRECTORY|O_NOFOLLOW|O_CLOEXEC`.
    pub(super) fn open_dir_chain(path: &Path) -> Result<File, OpenError> {
        if path.as_os_str().is_empty() {
            return Err(OpenError::Invalid(
                "directory path must not be empty".to_string(),
            ));
        }
        // Validate the full lexical shape before touching the filesystem so a
        // traversal component after a missing ancestor is still refused.
        for component in path.components() {
            match component {
                Component::RootDir | Component::CurDir => {}
                Component::Normal(part) => {
                    let name = part.to_str().ok_or_else(|| {
                        OpenError::Invalid("directory path is not valid UTF-8".to_string())
                    })?;
                    if name.is_empty() || name == "." || name == ".." {
                        return Err(OpenError::Invalid(
                            "directory path contains an invalid component".to_string(),
                        ));
                    }
                }
                Component::ParentDir | Component::Prefix(_) => {
                    return Err(OpenError::Invalid(
                        "directory path contains a traversal or prefix component".to_string(),
                    ));
                }
            }
        }
        let mut current = open_root_or_cwd(path.is_absolute())?;
        for component in path.components() {
            match component {
                Component::RootDir | Component::CurDir => continue,
                Component::Normal(part) => {
                    let name = part.to_str().ok_or_else(|| {
                        OpenError::Invalid("directory path is not valid UTF-8".to_string())
                    })?;
                    current = openat_dir_child(current.as_raw_fd(), name)?;
                }
                Component::ParentDir | Component::Prefix(_) => {
                    return Err(OpenError::Invalid(
                        "directory path contains a traversal or prefix component".to_string(),
                    ));
                }
            }
        }
        Ok(current)
    }

    pub(super) fn open_existing_pin_file(dir: &File) -> Result<Option<File>, OpenError> {
        let cname = cstring_name(super::RESTORE_PIN_FILE)?;
        // SAFETY: `dir` is a live directory fd and `cname` is NUL-terminated;
        // O_NOFOLLOW refuses a symlink leaf and O_NONBLOCK prevents a FIFO
        // from blocking the open.
        let fd = unsafe {
            openat(
                dir.as_raw_fd(),
                cname.as_ptr(),
                O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                Some(ENOENT) => OpenError::NotFound,
                Some(ELOOP) => OpenError::Invalid("restore pin path is a symlink".to_string()),
                _ => OpenError::Io(format!("cannot open restore pin: {error}")),
            });
        }
        // SAFETY: `openat` returned a fresh owned descriptor transferred once.
        Ok(Some(unsafe { File::from_raw_fd(fd) }))
    }

    pub(super) fn open_or_create_lock_file(dir: &File, name: &str) -> Result<File, OpenError> {
        let cname = cstring_name(name)?;
        // SAFETY: `dir` is a live directory fd and `cname` is NUL-terminated;
        // O_NOFOLLOW ensures a pre-existing symlink leaf is refused rather
        // than followed.
        let fd = unsafe {
            openat(
                dir.as_raw_fd(),
                cname.as_ptr(),
                O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC,
                0o600u32,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                Some(ELOOP) => OpenError::Invalid(format!("{name} must not be a symlink")),
                Some(ENOENT) => OpenError::NotFound,
                _ => OpenError::Io(format!("cannot open restore guard lock: {error}")),
            });
        }
        // SAFETY: `openat` returned a fresh owned descriptor transferred once.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

fn open_vm_dir_no_follow(runtime_dir: &Path, vm_id: &str) -> Result<Option<File>, RestorePinError> {
    if !crate::is_safe_id(vm_id) {
        return Err(RestorePinError::Invalid("unsafe vm_id".to_string()));
    }
    let runtime = match confined_ffi::open_dir_chain(runtime_dir) {
        Ok(dir) => dir,
        Err(confined_ffi::OpenError::NotFound) => return Ok(None),
        Err(confined_ffi::OpenError::Invalid(reason)) => {
            return Err(RestorePinError::Invalid(format!(
                "{}: {reason}",
                runtime_dir.display()
            )))
        }
        Err(confined_ffi::OpenError::Io(reason)) => {
            return Err(RestorePinError::Io(format!(
                "{}: {reason}",
                runtime_dir.display()
            )))
        }
    };
    let mut current = runtime;
    for (component, label) in [
        ("vms", "vms runtime directory"),
        (vm_id, "vm runtime directory"),
    ] {
        match confined_ffi::openat_dir_child(current.as_raw_fd(), component) {
            Ok(next) => current = next,
            Err(confined_ffi::OpenError::NotFound) => return Ok(None),
            Err(confined_ffi::OpenError::Invalid(reason)) => {
                return Err(RestorePinError::Invalid(format!("{label}: {reason}")))
            }
            Err(confined_ffi::OpenError::Io(error)) => {
                return Err(RestorePinError::Io(format!("{label}: {error}")))
            }
        }
    }
    Ok(Some(current))
}

fn read_restore_pin_from_dir(dir: &File) -> Result<Option<RestorePin>, RestorePinError> {
    let mut file = match confined_ffi::open_existing_pin_file(dir) {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(None),
        Err(confined_ffi::OpenError::NotFound) => return Ok(None),
        Err(confined_ffi::OpenError::Invalid(reason)) => {
            return Err(RestorePinError::Invalid(reason))
        }
        Err(confined_ffi::OpenError::Io(reason)) => return Err(RestorePinError::Io(reason)),
    };
    let metadata = file
        .metadata()
        .map_err(|error| RestorePinError::Io(format!("cannot stat restore pin: {error}")))?;
    if !metadata.file_type().is_file() {
        return Err(RestorePinError::Invalid(
            "restore pin path is not a regular file".to_string(),
        ));
    }
    if metadata.len() > MAX_RESTORE_PIN_BYTES {
        return Err(RestorePinError::Invalid(
            "restore pin file exceeds size limit".to_string(),
        ));
    }
    let mut bytes = Vec::new();
    let mut limited = (&mut file).take(MAX_RESTORE_PIN_BYTES + 1);
    limited
        .read_to_end(&mut bytes)
        .map_err(|error| RestorePinError::Io(format!("cannot read restore pin: {error}")))?;
    if bytes.len() as u64 > MAX_RESTORE_PIN_BYTES {
        return Err(RestorePinError::Invalid(
            "restore pin file exceeds size limit".to_string(),
        ));
    }
    parse_restore_pin_bytes(&bytes).map(Some)
}

/// Single confined no-follow read of the pin inside an already-resolved VM
/// runtime directory. The leaf is opened once with `O_NOFOLLOW|O_NONBLOCK`
/// and all validation/read operations use that single descriptor, so there
/// is no symlink-check-then-read TOCTOU window.
pub fn read_restore_pin_at_vm_dir(vm_dir: &Path) -> Result<Option<RestorePin>, RestorePinError> {
    let dir = match confined_ffi::open_dir_chain(vm_dir) {
        Ok(dir) => dir,
        Err(confined_ffi::OpenError::NotFound) => return Ok(None),
        Err(confined_ffi::OpenError::Invalid(reason)) => {
            return Err(RestorePinError::Invalid(format!(
                "{}: {reason}",
                vm_dir.display()
            )))
        }
        Err(confined_ffi::OpenError::Io(reason)) => {
            return Err(RestorePinError::Io(format!(
                "{}: {reason}",
                vm_dir.display()
            )))
        }
    };
    read_restore_pin_from_dir(&dir)
}

/// Confined shared read of `{runtime_dir}/vms/{vm_id}/ondemand-restore-pin.json`.
///
/// Missing runtime/vm directory or missing pin is `Ok(None)`. Symlinked
/// ancestors/leaf, non-regular files, oversized content, malformed JSON, and
/// invalid pin records are all errors so callers fail closed. The directory
/// walk uses no-follow fds and the leaf is opened once, avoiding the old
/// symlink_metadata-then-read TOCTOU window.
pub fn read_restore_pin(
    runtime_dir: &Path,
    vm_id: &str,
) -> Result<Option<RestorePin>, RestorePinError> {
    if !crate::is_safe_id(vm_id) {
        return Err(RestorePinError::Invalid("unsafe vm_id".to_string()));
    }
    let Some(vm_dir) = open_vm_dir_no_follow(runtime_dir, vm_id)? else {
        return Ok(None);
    };
    read_restore_pin_from_dir(&vm_dir)
}

/// Process-wide advisory lock serializing restore pin/staging acquisition with
/// snapshot deletion. Dropping the guard releases the lock.
#[derive(Debug)]
pub struct RestoreGuardLock {
    file: File,
}

impl Drop for RestoreGuardLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn lock_restore_guard_in_vm_dir(vm_dir: &File) -> Result<RestoreGuardLock, RestorePinError> {
    let file = match confined_ffi::open_or_create_lock_file(vm_dir, RESTORE_GUARD_LOCK_FILE) {
        Ok(file) => file,
        Err(confined_ffi::OpenError::NotFound) => {
            return Err(RestorePinError::Io(
                "vm runtime directory disappeared while acquiring restore guard".to_string(),
            ))
        }
        Err(confined_ffi::OpenError::Invalid(reason)) => {
            return Err(RestorePinError::Invalid(reason))
        }
        Err(confined_ffi::OpenError::Io(reason)) => return Err(RestorePinError::Io(reason)),
    };
    let metadata = file
        .metadata()
        .map_err(|error| RestorePinError::Io(format!("cannot stat restore guard lock: {error}")))?;
    if !metadata.file_type().is_file() {
        return Err(RestorePinError::Invalid(
            "restore guard lock path is not a regular file".to_string(),
        ));
    }
    file.lock()
        .map_err(|error| RestorePinError::Io(format!("cannot lock restore guard: {error}")))?;
    Ok(RestoreGuardLock { file })
}

/// Acquire the shared restore/snapshot-delete guard lock directly from an
/// already-resolved VM runtime directory path. The directory is opened through
/// a confined no-follow walk.
pub fn acquire_restore_guard_lock_at_vm_dir(
    vm_dir: &Path,
) -> Result<RestoreGuardLock, RestorePinError> {
    let dir = match confined_ffi::open_dir_chain(vm_dir) {
        Ok(dir) => dir,
        Err(confined_ffi::OpenError::NotFound) => {
            return Err(RestorePinError::Io(format!(
                "vm runtime directory {} does not exist",
                vm_dir.display()
            )))
        }
        Err(confined_ffi::OpenError::Invalid(reason)) => {
            return Err(RestorePinError::Invalid(format!(
                "{}: {reason}",
                vm_dir.display()
            )))
        }
        Err(confined_ffi::OpenError::Io(reason)) => {
            return Err(RestorePinError::Io(format!(
                "{}: {reason}",
                vm_dir.display()
            )))
        }
    };
    lock_restore_guard_in_vm_dir(&dir)
}

/// Acquire the shared restore/snapshot-delete guard lock, returning `None`
/// when the VM runtime directory does not exist (there can be no restore
/// attempt or runtime-owned pin to race with). Symlinked/non-directory
/// ancestors fail closed.
pub fn acquire_restore_guard_lock_if_vm_dir_exists(
    runtime_dir: &Path,
    vm_id: &str,
) -> Result<Option<RestoreGuardLock>, RestorePinError> {
    let Some(vm_dir) = open_vm_dir_no_follow(runtime_dir, vm_id)? else {
        return Ok(None);
    };
    lock_restore_guard_in_vm_dir(&vm_dir).map(Some)
}

/// Acquire the shared restore/snapshot-delete guard lock for an existing VM
/// runtime directory, failing when that directory is unavailable.
pub fn acquire_restore_guard_lock(
    runtime_dir: &Path,
    vm_id: &str,
) -> Result<RestoreGuardLock, RestorePinError> {
    acquire_restore_guard_lock_if_vm_dir_exists(runtime_dir, vm_id)?.ok_or_else(|| {
        RestorePinError::Io(format!(
            "vm runtime directory for {vm_id} does not exist under {}",
            runtime_dir.display()
        ))
    })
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

    #[test]
    fn read_pin_rejects_symlinked_ancestors_and_leaf() {
        use std::os::unix::fs::symlink;

        let dir = temp_root("symlink");
        let vm_dir = dir.join("vms/vm-1");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let pin = valid_pin(&dir.join("vms/vm-1/snapshots/snap-1").to_string_lossy());
        let external = dir.join("external-pin.json");
        std::fs::write(&external, serde_json::to_vec(&pin).unwrap()).unwrap();

        // Symlinked leaf: the target is a valid pin file but must never be
        // opened through the link.
        symlink(&external, vm_dir.join(RESTORE_PIN_FILE)).unwrap();
        assert!(matches!(
            read_restore_pin(&dir, "vm-1"),
            Err(RestorePinError::Invalid(_))
        ));
        assert!(matches!(
            read_restore_pin_at_vm_dir(&vm_dir),
            Err(RestorePinError::Invalid(_))
        ));
        assert!(std::fs::symlink_metadata(vm_dir.join(RESTORE_PIN_FILE))
            .unwrap()
            .file_type()
            .is_symlink());
        std::fs::remove_file(vm_dir.join(RESTORE_PIN_FILE)).unwrap();

        // Symlinked leaf-directory `vm-1`.
        let link_vm = dir.join("vms/vm-link");
        symlink(&vm_dir, &link_vm).unwrap();
        assert!(matches!(
            read_restore_pin(&dir, "vm-link"),
            Err(RestorePinError::Invalid(_))
        ));

        // Symlinked `vms` ancestor.
        let dir2 = temp_root("symlink-ancestor");
        let real_vms = dir.join("real-vms");
        std::fs::rename(dir.join("vms"), &real_vms).unwrap();
        symlink(&real_vms, dir2.join("vms")).unwrap();
        let real_vm_dir = real_vms.join("vm-1");
        std::fs::write(
            real_vm_dir.join(RESTORE_PIN_FILE),
            serde_json::to_vec(&pin).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            read_restore_pin(&dir2, "vm-1"),
            Err(RestorePinError::Invalid(_))
        ));

        // Symlinked runtime_dir itself.
        let dir3 = temp_root("symlink-runtime");
        let runtime_link = dir3.join("runtime-link");
        symlink(&dir, &runtime_link).unwrap();
        assert!(matches!(
            read_restore_pin(&runtime_link, "vm-1"),
            Err(RestorePinError::Invalid(_))
        ));
        // Traversal components are refused by the confined walk.
        let traversal = read_restore_pin(&dir.join("vms").join(".."), "vm-1");
        assert!(
            matches!(traversal, Err(RestorePinError::Invalid(_))),
            "traversal must fail closed, got {traversal:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
        let _ = std::fs::remove_dir_all(&dir3);
    }

    #[test]
    fn read_pin_rejects_non_regular_fifo_oversized_and_malformed_pin() {
        use std::ffi::CString;
        use std::os::raw::{c_char, c_int};
        use std::os::unix::ffi::OsStrExt;

        extern "C" {
            fn mkfifo(path: *const c_char, mode: u32) -> c_int;
        }

        let dir = temp_root("invalid");
        let vm_dir = dir.join("vms/vm-1");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let pin_path = vm_dir.join(RESTORE_PIN_FILE);
        let pin = valid_pin(&dir.join("vms/vm-1/snapshots/snap-1").to_string_lossy());

        // Malformed JSON and invalid record schema both fail closed.
        std::fs::write(&pin_path, b"{not-json").unwrap();
        assert!(matches!(
            read_restore_pin(&dir, "vm-1"),
            Err(RestorePinError::Invalid(_))
        ));
        let mut invalid = pin.clone();
        invalid.memory_restore_mode = MemoryRestoreMode::Copy;
        std::fs::write(&pin_path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(matches!(
            read_restore_pin(&dir, "vm-1"),
            Err(RestorePinError::Invalid(_))
        ));

        // Oversized pin fails closed without reading unbounded bytes.
        let oversized = vec![b'a'; usize::try_from(MAX_RESTORE_PIN_BYTES).unwrap() + 1];
        std::fs::write(&pin_path, oversized).unwrap();
        assert!(matches!(
            read_restore_pin(&dir, "vm-1"),
            Err(RestorePinError::Invalid(_))
        ));

        // A directory at the pin leaf is not a regular file.
        std::fs::remove_file(&pin_path).unwrap();
        std::fs::create_dir(&pin_path).unwrap();
        assert!(matches!(
            read_restore_pin(&dir, "vm-1"),
            Err(RestorePinError::Invalid(_))
        ));
        std::fs::remove_dir(&pin_path).unwrap();

        // A FIFO must not block the open and must fail closed as non-regular.
        let cpath = CString::new(pin_path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `cpath` is a valid NUL-terminated path for this call.
        let rc = unsafe { mkfifo(cpath.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());
        assert!(matches!(
            read_restore_pin(&dir, "vm-1"),
            Err(RestorePinError::Invalid(_))
        ));
        std::fs::remove_file(&pin_path).unwrap();

        // Missing pin is `None`; missing VM dir is `None`.
        assert_eq!(read_restore_pin(&dir, "vm-1").unwrap(), None);
        assert_eq!(read_restore_pin(&dir, "vm-missing").unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_guard_lock_serializes_holders_and_fails_closed_on_missing_or_symlink() {
        use std::os::unix::fs::symlink;
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = temp_root("lock");
        assert!(matches!(
            acquire_restore_guard_lock_if_vm_dir_exists(&dir, "vm-1"),
            Ok(None)
        ));
        let vm_dir = dir.join("vms/vm-1");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let first = acquire_restore_guard_lock_at_vm_dir(&vm_dir).unwrap();
        assert!(vm_dir.join(RESTORE_GUARD_LOCK_FILE).is_file());

        let vm_dir_thread = vm_dir.clone();
        let (tx, rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let acquired = acquire_restore_guard_lock_at_vm_dir(&vm_dir_thread);
            let _ = tx.send(acquired.is_ok());
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(150)).is_err(),
            "second guard holder must block while the first is alive"
        );
        drop(first);
        assert!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "second guard holder must proceed after release"
        );
        waiter.join().unwrap();

        // A symlinked lock leaf fails closed instead of following it.
        std::fs::remove_file(vm_dir.join(RESTORE_GUARD_LOCK_FILE)).unwrap();
        let external = dir.join("external-lock");
        std::fs::write(&external, b"").unwrap();
        symlink(&external, vm_dir.join(RESTORE_GUARD_LOCK_FILE)).unwrap();
        assert!(matches!(
            acquire_restore_guard_lock_at_vm_dir(&vm_dir),
            Err(RestorePinError::Invalid(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
