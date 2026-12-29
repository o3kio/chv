//! Durable, fail-closed restore marker and confined snapshot validation for
//! the Row 4 Core-managed VM snapshot restore.
//!
//! The marker is a small JSON record in the VM runtime directory that tracks
//! the three crash-sensitive phases of a restore:
//!
//! - `restore_intent` — written before spawning a fresh VMM / issuing
//!   `vm.restore`;
//! - `restored_paused` — written after the fresh VMM restored the snapshot
//!   into a paused state;
//! - `resuming` — written before issuing `/vm.resume`.
//!
//! Every marker operation traverses `vm_dir` with no-follow directory file
//! descriptors and operates on the marker entry relative to the pinned
//! directory fd. Snapshot artifacts are resolved and read entirely through
//! pinned directory fds; snapshot configs are validated with a strict,
//! duplicate-key-rejecting JSON parser and an allowlisted Cloud Hypervisor
//! `VmConfig` normalizer before they are compared with the persisted
//! authorized `vm-config.json`.

use nix::libc;
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
#[cfg(test)]
use std::cell::Cell;
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Marker file name inside `{runtime_dir}/vms/{vm_id}`.
pub const RESTORE_MARKER_FILE: &str = "restore-marker.json";
/// Maximum accepted marker file size. The record is two short fields; any
/// larger file is malformed (and bounded reads keep a hostile file from
/// exhausting memory).
const MAX_MARKER_BYTES: u64 = 16 * 1024;
/// Maximum snapshot path length recorded in the marker (mirrors the boundary
/// validator).
const MAX_SNAPSHOT_PATH_BYTES: usize = 4096;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestorePhase {
    RestoreIntent,
    RestoredPaused,
    Resuming,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreMarker {
    pub phase: RestorePhase,
    pub snapshot_path: String,
    /// Additive restore options recorded for crash recovery. Absent on
    /// pre-existing markers (defaults to Copy/no prefault). An OnDemand
    /// marker must never lose its durable restore pin.
    #[serde(
        default,
        skip_serializing_if = "chv_common::restore_options::RestoreOptions::is_none"
    )]
    pub restore_options: chv_common::restore_options::RestoreOptions,
}

#[derive(Debug)]
pub enum MarkerReadError {
    Io(io::Error),
    Invalid(String),
}

impl std::fmt::Display for MarkerReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "restore marker I/O error: {e}"),
            Self::Invalid(reason) => write!(f, "invalid restore marker: {reason}"),
        }
    }
}

impl std::error::Error for MarkerReadError {}

/// Failure class for [`resolve_new_snapshot_destination`].
///
/// `Invalid` is a deterministic refusal (bad identifier/path shape, symlink
/// component, or an already-existing destination leaf); `Io` is an
/// environmental failure while preparing the confined snapshot root.
#[derive(Debug)]
pub enum SnapshotDestinationError {
    Invalid(String),
    Io(String),
}

impl std::fmt::Display for SnapshotDestinationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(reason) => write!(f, "invalid snapshot destination: {reason}"),
            Self::Io(reason) => write!(f, "snapshot destination unavailable: {reason}"),
        }
    }
}

impl std::error::Error for SnapshotDestinationError {}

pub fn marker_path(vm_dir: &Path) -> PathBuf {
    vm_dir.join(RESTORE_MARKER_FILE)
}

/// Structural validation of a recorded snapshot directory path. The marker
/// always records the canonical absolute directory resolved by the runtime;
/// this re-check rejects every traversal, relative, empty, non-UTF-8, or
/// malformed-separator form before any caller acts on the path.
pub fn validate_snapshot_path(snapshot_path: &str) -> Result<(), MarkerReadError> {
    if snapshot_path.is_empty() {
        return Err(MarkerReadError::Invalid(
            "snapshot_path must not be empty".to_string(),
        ));
    }
    if snapshot_path.len() > MAX_SNAPSHOT_PATH_BYTES {
        return Err(MarkerReadError::Invalid(
            "snapshot_path is too long".to_string(),
        ));
    }
    if snapshot_path.contains('\0') {
        return Err(MarkerReadError::Invalid(
            "snapshot_path must not contain NUL".to_string(),
        ));
    }
    if snapshot_path.contains('\\') {
        return Err(MarkerReadError::Invalid(
            "snapshot_path must not contain backslash separators".to_string(),
        ));
    }
    if snapshot_path.ends_with('/') {
        return Err(MarkerReadError::Invalid(
            "snapshot_path must not end with a slash".to_string(),
        ));
    }
    let path = Path::new(snapshot_path);
    if !path.is_absolute() {
        return Err(MarkerReadError::Invalid(
            "snapshot_path must be absolute".to_string(),
        ));
    }
    for (index, segment) in snapshot_path.split('/').enumerate() {
        if index == 0 && segment.is_empty() {
            continue;
        }
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(MarkerReadError::Invalid(
                "snapshot_path contains an invalid path component".to_string(),
            ));
        }
    }
    let mut normal = 0usize;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => {
                let Some(part) = part.to_str() else {
                    return Err(MarkerReadError::Invalid(
                        "snapshot_path must be valid UTF-8".to_string(),
                    ));
                };
                if part.is_empty() || part == "." || part == ".." {
                    return Err(MarkerReadError::Invalid(
                        "snapshot_path contains an invalid path component".to_string(),
                    ));
                }
                normal += 1;
            }
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(MarkerReadError::Invalid(
                    "snapshot_path contains a traversal or prefix component".to_string(),
                ));
            }
        }
    }
    if normal == 0 {
        return Err(MarkerReadError::Invalid(
            "snapshot_path must name a snapshot directory".to_string(),
        ));
    }
    Ok(())
}

/// Validate a marker record's shape and path.
pub fn validate_marker(marker: &RestoreMarker) -> Result<(), MarkerReadError> {
    validate_snapshot_path(&marker.snapshot_path)?;
    marker
        .restore_options
        .validate()
        .map_err(|error| MarkerReadError::Invalid(format!("invalid restore options: {error}")))
}

// ---------------------------------------------------------------------------
// No-follow directory/file descriptor primitives
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum DirOpenError {
    NotFound,
    Invalid(String),
    Io(io::Error),
}

fn map_dir_open_error(error: io::Error, what: &str) -> DirOpenError {
    match error.raw_os_error() {
        Some(libc::ENOENT) => DirOpenError::NotFound,
        Some(libc::ELOOP) => DirOpenError::Invalid(format!("{what} must not be a symlink")),
        Some(libc::ENOTDIR) => DirOpenError::Invalid(format!(
            "{what} must be a real directory (not a symlink or non-directory)"
        )),
        _ => DirOpenError::Io(error),
    }
}

fn dir_open_error_to_string(error: DirOpenError, label: &str) -> String {
    match error {
        DirOpenError::NotFound => format!("{label} is unavailable: no such file or directory"),
        DirOpenError::Invalid(reason) => format!("{label}: {reason}"),
        DirOpenError::Io(error) => format!("{label} is unavailable: {error}"),
    }
}

fn cstring_name(name: &str) -> Result<CString, io::Error> {
    CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name contains NUL"))
}

fn open_root_or_cwd(absolute: bool) -> io::Result<File> {
    let base = if absolute { c"/" } else { c"." };
    // SAFETY: `base` is a valid NUL-terminated C string literal and `open`
    // only reads it during this call.
    let fd = unsafe {
        libc::open(
            base.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `open` returned a fresh owned descriptor transferred once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn openat_dir_child_raw(parent: RawFd, name: &str) -> io::Result<File> {
    let cname = cstring_name(name)?;
    // SAFETY: `parent` is a live directory fd and `cname` is NUL-terminated
    // and valid for the duration of the call.
    let fd = unsafe {
        libc::openat(
            parent,
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a fresh owned descriptor transferred once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Open `path` component-by-component from `/` (absolute) or the current
/// working directory (relative) with `O_DIRECTORY|O_NOFOLLOW|O_CLOEXEC`.
/// Missing components return `NotFound`; symlinks and non-directory
/// components return `Invalid`.
fn open_dir_chain_detailed(path: &Path) -> Result<File, DirOpenError> {
    if path.as_os_str().is_empty() {
        return Err(DirOpenError::Invalid(
            "directory path must not be empty".to_string(),
        ));
    }
    let mut current = open_root_or_cwd(path.is_absolute())
        .map_err(|e| map_dir_open_error(e, "directory root"))?;
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(part) => {
                let name = part.to_str().ok_or_else(|| {
                    DirOpenError::Invalid("directory path is not valid UTF-8".to_string())
                })?;
                if name.is_empty() || name == "." || name == ".." {
                    return Err(DirOpenError::Invalid(
                        "directory path contains an invalid component".to_string(),
                    ));
                }
                let next = openat_dir_child_raw(current.as_raw_fd(), name)
                    .map_err(|e| map_dir_open_error(e, &format!("component {name:?}")))?;
                current = next;
            }
            Component::ParentDir | Component::Prefix(_) => {
                return Err(DirOpenError::Invalid(
                    "directory path contains a traversal or prefix component".to_string(),
                ));
            }
        }
    }
    Ok(current)
}

fn open_dir_path_no_follow(path: &Path, label: &str) -> Result<File, String> {
    open_dir_chain_detailed(path).map_err(|e| dir_open_error_to_string(e, label))
}

fn openat_child_dir_no_follow(parent: RawFd, name: &str, label: &str) -> Result<File, String> {
    openat_dir_child_raw(parent, name)
        .map_err(|e| dir_open_error_to_string(map_dir_open_error(e, label), label))
}

fn fstatat_nofollow(dir_fd: RawFd, name: &str) -> io::Result<Option<libc::stat>> {
    let cname = cstring_name(name)?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `dir_fd` is an open directory, `cname` is NUL-terminated, and
    // `stat` is writable storage for one `libc::stat` initialized on success.
    let rc = unsafe {
        libc::fstatat(
            dir_fd,
            cname.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc == 0 {
        // SAFETY: `fstatat` succeeded, initializing the complete `stat`.
        Ok(Some(unsafe { stat.assume_init() }))
    } else {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            Ok(None)
        } else {
            Err(error)
        }
    }
}

/// Enumerate direct entry names of a directory fd, failing closed on a
/// `readdir` error instead of treating a partial/failed scan as an empty
/// directory.
fn read_confined_dir_names_fd(dir_fd: RawFd) -> Result<Vec<String>, String> {
    // SAFETY: `dir_fd` is a live directory fd; `dup` returns a fresh fd
    // that `fdopendir` takes ownership of on success.
    let dup_fd = unsafe { libc::dup(dir_fd) };
    if dup_fd < 0 {
        return Err(format!(
            "cannot duplicate directory fd: {}",
            io::Error::last_os_error()
        ));
    }
    // SAFETY: `dup_fd` is a fresh owned descriptor; `fdopendir` either
    // consumes it on success or leaves it owned by us on failure.
    let dirp = unsafe { libc::fdopendir(dup_fd) };
    if dirp.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: `fdopendir` failed without taking ownership.
        unsafe {
            libc::close(dup_fd);
        }
        return Err(format!("cannot enumerate directory: {error}"));
    }
    let mut names = Vec::new();
    let mut read_error = None;
    loop {
        nix::errno::Errno::clear();
        // SAFETY: `dirp` is a valid open directory stream; `readdir`
        // returns either NULL at end/error or a valid entry pointer until
        // the next call.
        let entry = unsafe { libc::readdir(dirp) };
        if entry.is_null() {
            let errno = nix::errno::Errno::last();
            if errno != nix::errno::Errno::UnknownErrno {
                read_error = Some(format!("cannot enumerate directory: {errno}"));
            }
            break;
        }
        // SAFETY: `entry` is non-null and points at the `d_name` field.
        let raw = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
        let Ok(name) = raw.to_str() else {
            continue;
        };
        if name == "." || name == ".." {
            continue;
        }
        names.push(name.to_string());
    }
    // SAFETY: `dirp` is the live directory stream returned by `fdopendir`.
    unsafe {
        libc::closedir(dirp);
    }
    if let Some(error) = read_error {
        return Err(error);
    }
    Ok(names)
}

fn stat_is_type(stat: &libc::stat, file_type: libc::mode_t) -> bool {
    (stat.st_mode & libc::S_IFMT) == file_type
}

fn stat_size(stat: &libc::stat) -> u64 {
    if stat.st_size < 0 {
        0
    } else {
        stat.st_size as u64
    }
}

fn sync_dir(dir: &File, #[cfg(test)] fail_hook: impl FnOnce() -> bool) -> io::Result<()> {
    #[cfg(test)]
    if fail_hook() {
        return Err(io::Error::from_raw_os_error(libc::EIO));
    }
    dir.sync_all()
}

#[cfg(test)]
thread_local! {
    static FAIL_MARKER_DIR_FSYNC: Cell<bool> = const { Cell::new(false) };
}

fn sync_marker_dir(dir: &File) -> io::Result<()> {
    #[cfg(test)]
    {
        sync_dir(dir, || FAIL_MARKER_DIR_FSYNC.with(|flag| flag.get()))
    }
    #[cfg(not(test))]
    {
        sync_dir(dir)
    }
}

// ---------------------------------------------------------------------------
// Restore marker read/write/clear
// ---------------------------------------------------------------------------

fn open_marker_dir(vm_dir: &Path) -> Result<File, DirOpenError> {
    open_dir_chain_detailed(vm_dir)
}

fn validate_existing_marker_entry(dir_fd: RawFd) -> Result<Option<libc::stat>, MarkerReadError> {
    let stat = fstatat_nofollow(dir_fd, RESTORE_MARKER_FILE).map_err(MarkerReadError::Io)?;
    if let Some(stat) = &stat {
        if stat_is_type(stat, libc::S_IFLNK) {
            return Err(MarkerReadError::Invalid(
                "marker path is a symlink".to_string(),
            ));
        }
        if !stat_is_type(stat, libc::S_IFREG) {
            return Err(MarkerReadError::Invalid(
                "marker path is not a regular file".to_string(),
            ));
        }
    }
    Ok(stat)
}

/// Read the restore marker for `vm_dir`.
///
/// `Ok(None)` means the marker file (or the vm directory itself) does not
/// exist (the normal no-restore state). Every other failure — including a
/// symlink ancestor/leaf, non-regular file, oversized file, invalid JSON,
/// unknown phase/field, or invalid snapshot path — is returned so callers
/// fail closed.
pub fn read_marker(vm_dir: &Path) -> Result<Option<RestoreMarker>, MarkerReadError> {
    let dir = match open_marker_dir(vm_dir) {
        Ok(dir) => dir,
        Err(DirOpenError::NotFound) => return Ok(None),
        Err(DirOpenError::Invalid(reason)) => return Err(MarkerReadError::Invalid(reason)),
        Err(DirOpenError::Io(error)) => return Err(MarkerReadError::Io(error)),
    };
    let Some(stat) = validate_existing_marker_entry(dir.as_raw_fd())? else {
        return Ok(None);
    };
    if stat_size(&stat) > MAX_MARKER_BYTES {
        return Err(MarkerReadError::Invalid(
            "marker file exceeds size limit".to_string(),
        ));
    }
    let cname = cstring_name(RESTORE_MARKER_FILE).map_err(MarkerReadError::Io)?;
    // SAFETY: `dir` is a live directory fd and `cname` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ELOOP) {
            return Err(MarkerReadError::Invalid(
                "marker path is a symlink".to_string(),
            ));
        }
        return Err(MarkerReadError::Io(error));
    }
    // SAFETY: `openat` returned a fresh owned descriptor transferred once.
    let mut file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata().map_err(MarkerReadError::Io)?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err(MarkerReadError::Invalid(
            "marker path is not a regular file".to_string(),
        ));
    }
    if metadata.len() > MAX_MARKER_BYTES {
        return Err(MarkerReadError::Invalid(
            "marker file exceeds size limit".to_string(),
        ));
    }
    let mut bytes = Vec::new();
    let mut limited = (&mut file).take(MAX_MARKER_BYTES + 1);
    limited
        .read_to_end(&mut bytes)
        .map_err(MarkerReadError::Io)?;
    if bytes.len() as u64 > MAX_MARKER_BYTES {
        return Err(MarkerReadError::Invalid(
            "marker file exceeds size limit".to_string(),
        ));
    }
    if bytes.is_empty() {
        return Err(MarkerReadError::Invalid("marker file is empty".to_string()));
    }
    let marker: RestoreMarker = serde_json::from_slice(&bytes)
        .map_err(|e| MarkerReadError::Invalid(format!("malformed marker JSON: {e}")))?;
    validate_marker(&marker)?;
    Ok(Some(marker))
}

/// Atomically write `marker` to `vm_dir/restore-marker.json`.
///
/// `vm_dir` is traversed no-follow; the temp file is created with
/// `O_CREAT|O_EXCL|O_NOFOLLOW`, written, fsynced, and renamed over the marker
/// relative to the pinned directory fd; the directory is fsynced afterwards.
/// An existing marker symlink or non-regular entry is refused.
pub fn write_marker(vm_dir: &Path, marker: &RestoreMarker) -> Result<(), MarkerReadError> {
    validate_marker(marker)?;
    let dir = match open_marker_dir(vm_dir) {
        Ok(dir) => dir,
        Err(DirOpenError::NotFound) => {
            return Err(MarkerReadError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                "vm runtime directory does not exist",
            )));
        }
        Err(DirOpenError::Invalid(reason)) => return Err(MarkerReadError::Invalid(reason)),
        Err(DirOpenError::Io(error)) => return Err(MarkerReadError::Io(error)),
    };
    let _ = validate_existing_marker_entry(dir.as_raw_fd())?;
    let bytes = serde_json::to_vec(marker)
        .map_err(|e| MarkerReadError::Invalid(format!("serialize marker: {e}")))?;
    if bytes.len() as u64 > MAX_MARKER_BYTES {
        return Err(MarkerReadError::Invalid(
            "serialized marker exceeds size limit".to_string(),
        ));
    }
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_name = format!(
        ".{RESTORE_MARKER_FILE}.{}.{}.tmp",
        std::process::id(),
        counter
    );
    let temp_c = cstring_name(&temp_name).map_err(MarkerReadError::Io)?;
    let marker_c = cstring_name(RESTORE_MARKER_FILE).map_err(MarkerReadError::Io)?;
    // SAFETY: `dir` is a live directory fd and `temp_c` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            temp_c.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600u32,
        )
    };
    if fd < 0 {
        return Err(MarkerReadError::Io(io::Error::last_os_error()));
    }
    // SAFETY: `openat` returned a fresh owned descriptor transferred once.
    let mut temp = unsafe { File::from_raw_fd(fd) };
    let write_result = (|| -> io::Result<()> {
        temp.write_all(&bytes)?;
        temp.sync_all()?;
        drop(temp);
        // SAFETY: both fds are the same live directory and both names are
        // NUL-terminated C strings valid for the call.
        let rc = unsafe {
            libc::renameat(
                dir.as_raw_fd(),
                temp_c.as_ptr(),
                dir.as_raw_fd(),
                marker_c.as_ptr(),
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        sync_marker_dir(&dir)?;
        Ok(())
    })();
    if write_result.is_err() {
        // SAFETY: `dir` is a live directory fd and `temp_c` is NUL-terminated;
        // best-effort cleanup of the temporary entry we created.
        unsafe {
            libc::unlinkat(dir.as_raw_fd(), temp_c.as_ptr(), 0);
        }
    }
    write_result.map_err(MarkerReadError::Io)
}

/// Clear the restore marker. A missing vm directory or marker is already
/// clear (`Ok`); a symlink ancestor/leaf or non-regular marker fails closed
/// instead of unlinking something unexpected.
///
/// The vm directory is opened before any unlink. Once the marker unlink
/// succeeds the clear is logically complete: a subsequent directory fsync
/// failure is logged and treated as success so callers do not report a failed
/// stop/delete/start after the marker is already gone.
pub fn clear_marker(vm_dir: &Path) -> Result<(), MarkerReadError> {
    let dir = match open_marker_dir(vm_dir) {
        Ok(dir) => dir,
        Err(DirOpenError::NotFound) => return Ok(()),
        Err(DirOpenError::Invalid(reason)) => return Err(MarkerReadError::Invalid(reason)),
        Err(DirOpenError::Io(error)) => return Err(MarkerReadError::Io(error)),
    };
    if validate_existing_marker_entry(dir.as_raw_fd())?.is_none() {
        return Ok(());
    }
    let marker_c = cstring_name(RESTORE_MARKER_FILE).map_err(MarkerReadError::Io)?;
    // SAFETY: `dir` is a live directory fd and `marker_c` is NUL-terminated;
    // unlinkat removes the validated directory entry without following links.
    let rc = unsafe { libc::unlinkat(dir.as_raw_fd(), marker_c.as_ptr(), 0) };
    if rc != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(());
        }
        return Err(MarkerReadError::Io(error));
    }
    if let Err(error) = sync_marker_dir(&dir) {
        tracing::warn!(
            error = %error,
            vm_dir = %vm_dir.display(),
            "restore marker removed but directory fsync failed; treating clear as complete"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Durable OnDemand restore pin read/write/clear and artifact fingerprints
// ---------------------------------------------------------------------------

/// Path of the OnDemand restore pin inside the VM runtime directory.
pub fn pin_path(vm_dir: &Path) -> PathBuf {
    vm_dir.join(chv_common::restore_pin::RESTORE_PIN_FILE)
}

fn validate_existing_pin_entry(dir_fd: RawFd) -> Result<Option<libc::stat>, MarkerReadError> {
    let stat = fstatat_nofollow(dir_fd, chv_common::restore_pin::RESTORE_PIN_FILE)
        .map_err(MarkerReadError::Io)?;
    if let Some(stat) = &stat {
        if stat_is_type(stat, libc::S_IFLNK) {
            return Err(MarkerReadError::Invalid(
                "restore pin path is a symlink".to_string(),
            ));
        }
        if !stat_is_type(stat, libc::S_IFREG) {
            return Err(MarkerReadError::Invalid(
                "restore pin path is not a regular file".to_string(),
            ));
        }
    }
    Ok(stat)
}

/// Read the durable OnDemand restore pin for `vm_dir`.
///
/// Delegates to the shared single-open confined reader in `chv-common` so the
/// runtime and BFF never diverge or retain a symlink-check/read TOCTOU window.
/// `Ok(None)` means no pin file exists. Symlinks, non-regular files,
/// oversized/malformed content, and invalid records all fail closed.
pub fn read_pin(
    vm_dir: &Path,
) -> Result<Option<chv_common::restore_pin::RestorePin>, MarkerReadError> {
    chv_common::restore_pin::read_restore_pin_at_vm_dir(vm_dir).map_err(|error| match error {
        chv_common::restore_pin::RestorePinError::Invalid(reason) => {
            MarkerReadError::Invalid(reason)
        }
        chv_common::restore_pin::RestorePinError::Io(reason) => {
            MarkerReadError::Io(io::Error::other(reason))
        }
    })
}

/// Atomically write a validated OnDemand restore pin into `vm_dir`.
pub fn write_pin(
    vm_dir: &Path,
    pin: &chv_common::restore_pin::RestorePin,
) -> Result<(), MarkerReadError> {
    pin.validate()
        .map_err(|error| MarkerReadError::Invalid(error.to_string()))?;
    let dir = match open_marker_dir(vm_dir) {
        Ok(dir) => dir,
        Err(DirOpenError::NotFound) => {
            return Err(MarkerReadError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                "vm runtime directory does not exist",
            )));
        }
        Err(DirOpenError::Invalid(reason)) => return Err(MarkerReadError::Invalid(reason)),
        Err(DirOpenError::Io(error)) => return Err(MarkerReadError::Io(error)),
    };
    let _ = validate_existing_pin_entry(dir.as_raw_fd())?;
    let bytes = serde_json::to_vec(pin)
        .map_err(|error| MarkerReadError::Invalid(format!("serialize restore pin: {error}")))?;
    if bytes.len() as u64 > chv_common::restore_pin::MAX_RESTORE_PIN_BYTES {
        return Err(MarkerReadError::Invalid(
            "serialized restore pin exceeds size limit".to_string(),
        ));
    }
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_name = format!(
        ".{}.{}.{}.tmp",
        chv_common::restore_pin::RESTORE_PIN_FILE,
        std::process::id(),
        counter
    );
    let temp_c = cstring_name(&temp_name).map_err(MarkerReadError::Io)?;
    let pin_c =
        cstring_name(chv_common::restore_pin::RESTORE_PIN_FILE).map_err(MarkerReadError::Io)?;
    // SAFETY: `dir` is a live directory fd and `temp_c` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            temp_c.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600u32,
        )
    };
    if fd < 0 {
        return Err(MarkerReadError::Io(io::Error::last_os_error()));
    }
    // SAFETY: `openat` returned a fresh owned descriptor transferred once.
    let mut temp = unsafe { File::from_raw_fd(fd) };
    let write_result = (|| -> io::Result<()> {
        temp.write_all(&bytes)?;
        temp.sync_all()?;
        drop(temp);
        // SAFETY: both fds are the same live directory and both names are
        // NUL-terminated C strings valid for the call.
        let rc = unsafe {
            libc::renameat(
                dir.as_raw_fd(),
                temp_c.as_ptr(),
                dir.as_raw_fd(),
                pin_c.as_ptr(),
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        sync_marker_dir(&dir)?;
        Ok(())
    })();
    if write_result.is_err() {
        // SAFETY: best-effort cleanup of the temporary entry we created.
        unsafe {
            libc::unlinkat(dir.as_raw_fd(), temp_c.as_ptr(), 0);
        }
    }
    write_result.map_err(MarkerReadError::Io)
}

/// Clear the durable OnDemand restore pin. Missing vm directory or pin is
/// already clear (`Ok`); symlink/non-regular entries fail closed.
pub fn clear_pin(vm_dir: &Path) -> Result<(), MarkerReadError> {
    let dir = match open_marker_dir(vm_dir) {
        Ok(dir) => dir,
        Err(DirOpenError::NotFound) => return Ok(()),
        Err(DirOpenError::Invalid(reason)) => return Err(MarkerReadError::Invalid(reason)),
        Err(DirOpenError::Io(error)) => return Err(MarkerReadError::Io(error)),
    };
    if validate_existing_pin_entry(dir.as_raw_fd())?.is_none() {
        return Ok(());
    }
    let pin_c =
        cstring_name(chv_common::restore_pin::RESTORE_PIN_FILE).map_err(MarkerReadError::Io)?;
    // SAFETY: `dir` is a live directory fd and `pin_c` is NUL-terminated.
    let rc = unsafe { libc::unlinkat(dir.as_raw_fd(), pin_c.as_ptr(), 0) };
    if rc != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(());
        }
        return Err(MarkerReadError::Io(error));
    }
    if let Err(error) = sync_marker_dir(&dir) {
        tracing::warn!(
            error = %error,
            vm_dir = %vm_dir.display(),
            "restore pin removed but directory fsync failed; treating clear as complete"
        );
    }
    Ok(())
}

/// Derive the allowed `memory-ranges` artifact size from the snapshot config.
///
/// Cloud Hypervisor v53 writes a guest-memory image whose length matches the
/// configured RAM (plus any hotplug allocations). Parsing the strict config
/// here ties the bound to the snapshot being validated instead of imposing a
/// fixed small-VM cap that made realistic guests unrestorable. The result is
/// clamped to an independent absolute ceiling so an untrusted snapshot config
/// cannot make the bound unbounded.
fn snapshot_memory_ranges_max_bytes(config_bytes: &[u8]) -> Result<u64, String> {
    let config = parse_strict_json(config_bytes, "snapshot config.json")?;
    let Some(memory) = config.get("memory") else {
        return Ok(MAX_SNAPSHOT_MEMORY_RANGES_BYTES);
    };
    let object = memory
        .as_object()
        .ok_or_else(|| "snapshot config.json memory must be an object".to_string())?;
    let Some(size) = object.get("size") else {
        return Ok(MAX_SNAPSHOT_MEMORY_RANGES_BYTES);
    };
    let size = size.as_u64().ok_or_else(|| {
        "snapshot config.json memory.size must be a non-negative integer".to_string()
    })?;
    // #1204 B4.1: the reserved region is `size + hotplug_size`; add it with
    // checked arithmetic before clamping to the reviewed absolute ceiling.
    // `hotplugged_size` is tolerated here only so malformed/untrusted configs
    // cannot under-bound artifact inspection; strict normalization rejects it
    // during restore validation.
    let mut total = size;
    for key in ["hotplug_size", "hotplugged_size"] {
        let Some(value) = object.get(key) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let extra = value.as_u64().ok_or_else(|| {
            format!("snapshot config.json memory.{key} must be a non-negative integer")
        })?;
        total = total
            .checked_add(extra)
            .ok_or_else(|| "snapshot memory-ranges size bound overflow".to_string())?;
    }
    let bound = total.max(MAX_SNAPSHOT_MEMORY_RANGES_BYTES);
    Ok(bound.min(MAX_SNAPSHOT_MEMORY_RANGES_ABSOLUTE_BYTES))
}

/// Stream-fingerprint the three required snapshot artifacts in `snapshot_dir`
/// through no-follow directory/file descriptors.
pub fn fingerprint_snapshot_dir(
    snapshot_dir: &Path,
) -> Result<Vec<chv_common::restore_pin::SnapshotFileFingerprint>, String> {
    let dir_fd = open_dir_path_no_follow(snapshot_dir, "snapshot directory")?;
    let config_bytes = read_named_regular_file(
        dir_fd.as_raw_fd(),
        SNAPSHOT_CONFIG_FILE,
        MAX_SNAPSHOT_JSON_BYTES,
        "snapshot config.json",
    )?;
    let memory_ranges_max = snapshot_memory_ranges_max_bytes(&config_bytes)?;
    let mut out = Vec::with_capacity(SNAPSHOT_ARTIFACTS.len());
    let mut buffer = vec![0u8; STAGE_COPY_CHUNK_BYTES];
    for (name, max_bytes, label) in SNAPSHOT_ARTIFACTS {
        let max_bytes = if name == SNAPSHOT_MEMORY_RANGES_FILE {
            memory_ranges_max
        } else {
            max_bytes
        };
        let (mut file, expected_len) =
            open_named_regular_file(dir_fd.as_raw_fd(), name, max_bytes, label)?;
        let mut hasher = chv_common::Sha256Hasher::new();
        if name == SNAPSHOT_CONFIG_FILE {
            // Hash the same config bytes that derived the memory-ranges bound;
            // reject a config that changed after that read instead of pinning
            // a fingerprint that does not match the derived limit.
            let mut current = Vec::new();
            (&file)
                .take(MAX_SNAPSHOT_JSON_BYTES.saturating_add(1))
                .read_to_end(&mut current)
                .map_err(|error| format!("cannot read {label}: {error}"))?;
            if expected_len != config_bytes.len() as u64 || current != config_bytes {
                return Err(format!("{label} changed while being fingerprinted"));
            }
            hasher.update(&config_bytes);
            out.push(chv_common::restore_pin::SnapshotFileFingerprint {
                name: name.to_string(),
                size: config_bytes.len() as u64,
                sha256: hasher.finalize_hex(),
            });
            continue;
        }
        let mut total = 0u64;
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| format!("cannot read {label}: {error}"))?;
            if read == 0 {
                break;
            }
            total = total
                .checked_add(read as u64)
                .ok_or_else(|| format!("{label} exceeds the {max_bytes} byte limit"))?;
            if total > max_bytes {
                return Err(format!("{label} exceeds the {max_bytes} byte limit"));
            }
            hasher.update(&buffer[..read]);
        }
        if total != expected_len {
            return Err(format!("{label} changed while being fingerprinted"));
        }
        out.push(chv_common::restore_pin::SnapshotFileFingerprint {
            name: name.to_string(),
            size: total,
            sha256: hasher.finalize_hex(),
        });
    }
    Ok(out)
}

/// Verify a pin's recorded artifacts still match the files on disk.
pub fn verify_restore_pin_artifacts(
    pin: &chv_common::restore_pin::RestorePin,
) -> Result<(), String> {
    pin.validate().map_err(|error| error.to_string())?;
    let canonical = fingerprint_snapshot_dir(Path::new(&pin.canonical_snapshot_path))?;
    if canonical != pin.canonical_artifacts {
        return Err("canonical snapshot artifacts no longer match the restore pin".to_string());
    }
    if let Some(staging) = &pin.staging_snapshot_path {
        let staged = fingerprint_snapshot_dir(Path::new(staging))?;
        if staged != pin.staging_artifacts {
            return Err("staged snapshot artifacts no longer match the restore pin".to_string());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Snapshot artifacts, strict JSON parsing, and pinned confinement
// ---------------------------------------------------------------------------

/// Snapshot artifact file names required by Cloud Hypervisor restore.
pub const SNAPSHOT_CONFIG_FILE: &str = "config.json";
pub const SNAPSHOT_STATE_FILE: &str = "state.json";
pub const SNAPSHOT_MEMORY_RANGES_FILE: &str = "memory-ranges";
/// Bounded read limit for snapshot JSON artifacts.
pub const MAX_SNAPSHOT_JSON_BYTES: u64 = 4 * 1024 * 1024;
/// Minimum bound on the Cloud Hypervisor v53 `memory-ranges` guest-memory
/// image. In CH v53 the artifact length tracks configured guest RAM (not a
/// small metadata header), so the real limit is derived from the validated
/// snapshot config's memory size; this floor keeps small fixtures bounded and
/// rejects clearly oversized files even when config memory lacks a size.
pub const MAX_SNAPSHOT_MEMORY_RANGES_BYTES: u64 = 256 * 1024 * 1024;
/// Independent absolute ceiling (1 TiB) for the config-derived
/// `memory-ranges` bound. The snapshot config is untrusted input, so its
/// declared memory size must never make the bound unbounded.
pub const MAX_SNAPSHOT_MEMORY_RANGES_ABSOLUTE_BYTES: u64 = 1024 * 1024 * 1024 * 1024;
const MAX_SNAPSHOT_PATH_BYTES_FOR_RESOLVE: usize = 4096;
const SNAPSHOT_ARTIFACTS: [(&str, u64, &str); 3] = [
    (
        SNAPSHOT_CONFIG_FILE,
        MAX_SNAPSHOT_JSON_BYTES,
        "snapshot config.json",
    ),
    (
        SNAPSHOT_STATE_FILE,
        MAX_SNAPSHOT_JSON_BYTES,
        "snapshot state.json",
    ),
    (
        SNAPSHOT_MEMORY_RANGES_FILE,
        MAX_SNAPSHOT_MEMORY_RANGES_BYTES,
        "snapshot memory-ranges",
    ),
];

/// Strict single-component VM id validation delegating to the canonical
/// shared safe-id contract in `chv-common`.
pub fn is_safe_vm_id(value: &str) -> bool {
    chv_common::is_safe_id(value)
}

struct StrictJson(serde_json::Value);

struct StrictJsonVisitor;

impl<'de> Visitor<'de> for StrictJsonVisitor {
    type Value = StrictJson;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value without duplicate object keys")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::Bool(value)))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::Number(value.into())))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::Number(value.into())))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
        let number = serde_json::Number::from_f64(value)
            .ok_or_else(|| E::custom("non-finite JSON number"))?;
        Ok(StrictJson(serde_json::Value::Number(number)))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::String(value.to_string())))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::String(value)))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::Null))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::Null))
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        StrictJson::deserialize(deserializer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = access.next_element::<StrictJson>()? {
            items.push(item.0);
        }
        Ok(StrictJson(serde_json::Value::Array(items)))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
        let mut map = serde_json::Map::new();
        while let Some(key) = access.next_key::<String>()? {
            if map.contains_key(&key) {
                return Err(de::Error::custom(format!("duplicate object key {key:?}")));
            }
            let value = access.next_value::<StrictJson>()?.0;
            map.insert(key, value);
        }
        Ok(StrictJson(serde_json::Value::Object(map)))
    }
}

impl<'de> Deserialize<'de> for StrictJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(StrictJsonVisitor)
    }
}

/// Parse bounded JSON while rejecting duplicate object keys at every nesting
/// level and rejecting trailing data.
pub fn parse_strict_json(bytes: &[u8], label: &str) -> Result<serde_json::Value, String> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(format!("{label} is empty"));
    }
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let parsed = StrictJson::deserialize(&mut deserializer)
        .map_err(|error| format!("{label} is not valid JSON: {error}"))?;
    deserializer
        .end()
        .map_err(|error| format!("{label} has trailing data: {error}"))?;
    Ok(parsed.0)
}

/// Read a regular, non-symlink file with a hard size bound. Refuses symlinks
/// at open time too (`O_NOFOLLOW`) so a race cannot turn a validated artifact
/// into a link to a host file. Retained for non-snapshot callers; snapshot and
/// marker loading use fd-relative reads instead.
pub fn read_bounded_regular_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!("{} must not be a symlink", path.display()));
    }
    if !metadata.file_type().is_file() {
        return Err(format!("{} must be a regular file", path.display()));
    }
    if metadata.len() > max_bytes {
        return Err(format!(
            "{} exceeds the {} byte limit",
            path.display(),
            max_bytes
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let opened = file
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    if !opened.file_type().is_file() {
        return Err(format!("{} must be a regular file", path.display()));
    }
    if opened.len() > max_bytes {
        return Err(format!(
            "{} exceeds the {} byte limit",
            path.display(),
            max_bytes
        ));
    }
    let mut bytes = Vec::new();
    let mut limited = (&file).take(max_bytes.saturating_add(1));
    limited
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "{} exceeds the {} byte limit",
            path.display(),
            max_bytes
        ));
    }
    Ok(bytes)
}

/// Open one named regular file relative to a pinned directory fd, failing
/// closed on symlinks, non-regular files, and size limits before reading.
fn open_named_regular_file(
    dir_fd: RawFd,
    name: &str,
    max_bytes: u64,
    label: &str,
) -> Result<(File, u64), String> {
    let cname = cstring_name(name).map_err(|e| format!("{label} name is invalid: {e}"))?;
    // SAFETY: `dir_fd` is a live directory fd and `cname` is NUL-terminated;
    // `openat` reads no memory beyond those arguments.
    let fd = unsafe {
        libc::openat(
            dir_fd,
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ELOOP) {
            return Err(format!("{label} must not be a symlink"));
        }
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Err(format!("{label} is missing"));
        }
        return Err(format!("cannot open {label}: {error}"));
    }
    // SAFETY: `openat` returned a fresh owned descriptor transferred once.
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file
        .metadata()
        .map_err(|e| format!("cannot stat {label}: {e}"))?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err(format!("{label} must be a regular file"));
    }
    if metadata.len() > max_bytes {
        return Err(format!("{label} exceeds the {max_bytes} byte limit"));
    }
    Ok((file, metadata.len()))
}

/// Read one named regular file relative to a pinned directory fd, failing
/// closed on symlinks, non-regular files, and size limits before reading.
fn read_named_regular_file(
    dir_fd: RawFd,
    name: &str,
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    let (file, _len) = open_named_regular_file(dir_fd, name, max_bytes, label)?;
    let mut bytes = Vec::new();
    let mut limited = (&file).take(max_bytes.saturating_add(1));
    limited
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {label}: {e}"))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!("{label} exceeds the {max_bytes} byte limit"));
    }
    Ok(bytes)
}

/// Validate that a named entry is an existing regular file within `max_bytes`
/// without reading its contents into memory.
fn validate_named_regular_file(
    dir_fd: RawFd,
    name: &str,
    max_bytes: u64,
    label: &str,
) -> Result<(), String> {
    let (_file, _len) = open_named_regular_file(dir_fd, name, max_bytes, label)?;
    Ok(())
}

fn validate_clean_snapshot_request(requested: &str) -> Result<PathBuf, String> {
    if requested.is_empty() {
        return Err("snapshot_path must not be empty".to_string());
    }
    if requested.len() > MAX_SNAPSHOT_PATH_BYTES_FOR_RESOLVE {
        return Err("snapshot_path is too long".to_string());
    }
    if requested.contains('\0') {
        return Err("snapshot_path must not contain NUL".to_string());
    }
    if requested.contains('\\') {
        return Err("snapshot_path must not contain backslash separators".to_string());
    }
    if requested.ends_with('/') {
        return Err("snapshot_path must not end with a slash".to_string());
    }
    let absolute = requested.starts_with('/');
    let segments: Vec<&str> = requested.split('/').collect();
    if absolute {
        if segments.first().copied() != Some("") {
            return Err("snapshot_path must be absolute or a single relative name".to_string());
        }
        if segments.len() < 2 {
            return Err("snapshot_path must name a snapshot directory".to_string());
        }
        for segment in segments.iter().skip(1) {
            if segment.is_empty()
                || *segment == "."
                || *segment == ".."
                || segment.chars().any(char::is_control)
            {
                return Err("snapshot_path contains an invalid path component".to_string());
            }
        }
        let leaf = segments
            .last()
            .copied()
            .ok_or_else(|| "snapshot_path must name a snapshot directory".to_string())?;
        if !is_safe_vm_id(leaf) {
            return Err("snapshot_path leaf name is unsafe".to_string());
        }
    } else {
        if segments.len() != 1 || segments[0].is_empty() {
            return Err(
                "relative snapshot_path must be a single snapshot directory name".to_string(),
            );
        }
        if !is_safe_vm_id(segments[0]) {
            return Err("relative snapshot_path name is unsafe".to_string());
        }
    }
    let path = PathBuf::from(requested);
    for component in path.components() {
        match component {
            Component::RootDir | Component::Normal(_) => {}
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err("snapshot_path contains a traversal or prefix component".to_string())
            }
        }
    }
    Ok(path)
}

fn absolute_clean_path(path: &Path, label: &str) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("{label} cannot determine current directory: {e}"))?
            .join(path)
    };
    let mut out = PathBuf::from("/");
    for component in absolute.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(part) => out.push(part),
            Component::ParentDir | Component::Prefix(_) => {
                return Err(format!("{label} contains an invalid path component"));
            }
        }
    }
    Ok(out)
}

fn snapshot_destination_dir_error(error: io::Error, label: &str) -> SnapshotDestinationError {
    match error.raw_os_error() {
        Some(libc::ELOOP) => {
            SnapshotDestinationError::Invalid(format!("{label} must not be a symlink"))
        }
        Some(libc::ENOTDIR) => SnapshotDestinationError::Invalid(format!(
            "{label} must be a real directory (not a symlink or non-directory)"
        )),
        _ => SnapshotDestinationError::Io(format!("{label} is unavailable: {error}")),
    }
}

/// Ensure `parent/name` is a real directory without following symlinks.
/// Creates it with `mkdirat` only when missing, then opens it with
/// `O_DIRECTORY|O_NOFOLLOW` (so an existing symlink or non-directory fails
/// closed even across the create/open race).
fn ensure_child_dir_no_follow(
    parent: RawFd,
    name: &str,
    label: &str,
) -> Result<File, SnapshotDestinationError> {
    let cname = cstring_name(name)
        .map_err(|error| SnapshotDestinationError::Invalid(format!("{label}: {error}")))?;
    // SAFETY: `parent` is a live directory fd and `cname` is a valid
    // NUL-terminated string for the duration of the call.
    let rc = unsafe { libc::mkdirat(parent, cname.as_ptr(), 0o755) };
    if rc != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EEXIST) {
            return Err(SnapshotDestinationError::Io(format!(
                "{label} cannot create directory: {error}"
            )));
        }
    }
    openat_dir_child_raw(parent, name).map_err(|error| snapshot_destination_dir_error(error, label))
}

/// Ensure an absolute directory chain exists, creating missing components
/// under no-follow directory fds. Any symlink/non-directory component is
/// refused rather than traversed.
fn ensure_absolute_dir_chain_no_follow(
    path: &Path,
    label: &str,
) -> Result<File, SnapshotDestinationError> {
    if !path.is_absolute() {
        return Err(SnapshotDestinationError::Invalid(format!(
            "{label} must be absolute"
        )));
    }
    let mut current = open_root_or_cwd(true)
        .map_err(|error| SnapshotDestinationError::Io(format!("{label} root: {error}")))?;
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(part) => {
                let name = part.to_str().ok_or_else(|| {
                    SnapshotDestinationError::Invalid(format!("{label} is not valid UTF-8"))
                })?;
                if name.is_empty() || name == "." || name == ".." {
                    return Err(SnapshotDestinationError::Invalid(format!(
                        "{label} contains an invalid component"
                    )));
                }
                current = ensure_child_dir_no_follow(
                    current.as_raw_fd(),
                    name,
                    &format!("{label} component {name:?}"),
                )?;
            }
            Component::ParentDir | Component::Prefix(_) => {
                return Err(SnapshotDestinationError::Invalid(format!(
                    "{label} contains a traversal or prefix component"
                )));
            }
        }
    }
    Ok(current)
}

struct ParsedSnapshotDestination {
    canonical_root: PathBuf,
    leaf_name: String,
}

/// Validate an operator-supplied snapshot destination shape before any
/// filesystem access. The requested value has the same shape the Core runtime
/// has always accepted: a single safe relative name, or an absolute path
/// directly under this VM's snapshot root.
fn parse_snapshot_destination(
    runtime_dir: &Path,
    vm_id: &str,
    requested: &str,
) -> Result<ParsedSnapshotDestination, SnapshotDestinationError> {
    if !is_safe_vm_id(vm_id) {
        return Err(SnapshotDestinationError::Invalid(
            "unsafe vm_id for vm snapshot".to_string(),
        ));
    }
    let requested_path =
        validate_clean_snapshot_request(requested).map_err(SnapshotDestinationError::Invalid)?;
    let canonical_runtime = absolute_clean_path(runtime_dir, "runtime dir")
        .map_err(SnapshotDestinationError::Invalid)?;
    let canonical_root = canonical_runtime.join("vms").join(vm_id).join("snapshots");
    let leaf_name = if requested_path.is_absolute() {
        let parent = requested_path.parent().ok_or_else(|| {
            SnapshotDestinationError::Invalid(
                "absolute snapshot destination must name a directory".to_string(),
            )
        })?;
        if parent != canonical_root {
            return Err(SnapshotDestinationError::Invalid(
                "absolute snapshot destination must be directly under the snapshot root"
                    .to_string(),
            ));
        }
        requested_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                SnapshotDestinationError::Invalid(
                    "snapshot destination must end in a snapshot directory name".to_string(),
                )
            })?
            .to_string()
    } else {
        requested_path
            .to_str()
            .ok_or_else(|| {
                SnapshotDestinationError::Invalid(
                    "relative snapshot destination must be valid UTF-8".to_string(),
                )
            })?
            .to_string()
    };
    if !is_safe_vm_id(&leaf_name) {
        return Err(SnapshotDestinationError::Invalid(
            "snapshot destination leaf name is unsafe".to_string(),
        ));
    }
    Ok(ParsedSnapshotDestination {
        canonical_root,
        leaf_name,
    })
}

/// Outcome of the fail-closed empty snapshot-leaf cleanup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotDestinationCleanup {
    /// The provably empty destination leaf was removed.
    Removed,
    /// The destination leaf was already absent.
    Missing,
    /// The leaf was preserved: non-empty (partial artifacts), a symlink or
    /// other non-directory, or it changed while being inspected.
    Preserved,
}

/// Validate and atomically create a new VM snapshot destination confined to
/// `{runtime_dir}/vms/{vm_id}/snapshots`.
///
/// The requested value has the same shape the Core runtime has always
/// accepted: a single safe relative name, or an absolute path directly under
/// this VM's snapshot root. Structural validation happens BEFORE any
/// directory is created, all directory traversal is no-follow, and the
/// destination leaf is created atomically with `mkdirat` against the pinned
/// no-follow snapshot-root fd. A pre-existing leaf (file, directory, or
/// symlink), including one created concurrently, is refused via `EEXIST` and
/// never reused. The created leaf is reopened with `O_DIRECTORY|O_NOFOLLOW`
/// to reject a symlink/non-directory swapped in during the create/open
/// window. This removes the earlier check-then-create TOCTOU: Cloud
/// Hypervisor no longer creates the leaf itself, and a same-host writer
/// cannot redirect the hypervisor's snapshot destination by pre-planting a
/// leaf.
pub fn resolve_new_snapshot_destination(
    runtime_dir: &Path,
    vm_id: &str,
    requested: &str,
) -> Result<PathBuf, SnapshotDestinationError> {
    let parsed = parse_snapshot_destination(runtime_dir, vm_id, requested)?;
    let canonical_runtime = absolute_clean_path(runtime_dir, "runtime dir")
        .map_err(SnapshotDestinationError::Invalid)?;
    let leaf_name = parsed.leaf_name;

    // Only structurally valid requests may create missing runtime/snapshot
    // directories. Every step is no-follow, so a symlinked ancestor cannot
    // redirect the snapshot outside the VM's snapshot root.
    let runtime_fd = ensure_absolute_dir_chain_no_follow(&canonical_runtime, "runtime dir")?;
    let vms_fd = ensure_child_dir_no_follow(runtime_fd.as_raw_fd(), "vms", "vms root")?;
    let vm_dir_fd = ensure_child_dir_no_follow(vms_fd.as_raw_fd(), vm_id, "vm runtime dir")?;
    let snapshots_fd =
        ensure_child_dir_no_follow(vm_dir_fd.as_raw_fd(), "snapshots", "snapshot root")?;
    let cname = cstring_name(&leaf_name)
        .map_err(|error| SnapshotDestinationError::Invalid(format!("leaf name: {error}")))?;
    // SAFETY: `snapshots_fd` is a live directory fd and `cname` is a
    // NUL-terminated single entry name valid for the call. `mkdirat` creates
    // the leaf atomically without following a symlink and fails with EEXIST
    // if any entry (including a concurrent creator's) already occupies it.
    let rc = unsafe { libc::mkdirat(snapshots_fd.as_raw_fd(), cname.as_ptr(), 0o755) };
    if rc != 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::EEXIST) => Err(SnapshotDestinationError::Invalid(format!(
                "snapshot destination {leaf_name:?} already exists"
            ))),
            Some(libc::ELOOP) | Some(libc::ENOTDIR) => Err(snapshot_destination_dir_error(
                error,
                &format!("snapshot destination {leaf_name:?}"),
            )),
            _ => Err(SnapshotDestinationError::Io(format!(
                "cannot create snapshot destination {leaf_name:?}: {error}"
            ))),
        };
    }
    // Reopen the freshly created leaf through the pinned snapshot-root fd with
    // O_DIRECTORY|O_NOFOLLOW so a writer racing the mkdirat/openat window
    // cannot substitute a symlink or non-directory.
    drop(
        openat_dir_child_raw(snapshots_fd.as_raw_fd(), &leaf_name).map_err(|error| {
            snapshot_destination_dir_error(error, &format!("snapshot destination {leaf_name:?}"))
        })?,
    );
    let _ = snapshots_fd.sync_all();
    Ok(parsed.canonical_root.join(leaf_name))
}

fn open_existing_child_dir_for_cleanup(
    parent: &File,
    name: &str,
    label: &str,
) -> Result<Option<File>, SnapshotDestinationError> {
    match openat_dir_child_raw(parent.as_raw_fd(), name) {
        Ok(dir) => Ok(Some(dir)),
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => Ok(None),
        Err(error) => Err(snapshot_destination_dir_error(error, label)),
    }
}

/// Fail-closed cleanup of a snapshot destination leaf after a definite
/// pre-snapshot or Cloud Hypervisor failure.
///
/// Reopens the confined runtime chain WITHOUT creating any directory, opens
/// the leaf as a real directory with `O_DIRECTORY|O_NOFOLLOW`, and removes it
/// with `unlinkat(AT_REMOVEDIR)` only when directory enumeration PROVES the
/// leaf is empty. A missing chain/leaf is `Missing`. Partial artifacts,
/// symlinks, files, unreadable directories, or a leaf whose identity changed
/// during inspection are preserved (`Preserved`) or reported as an error and
/// never recursively deleted. Callers must not invoke this for an ambiguous
/// transport outcome where the snapshot may still have committed.
pub fn cleanup_empty_snapshot_destination(
    runtime_dir: &Path,
    vm_id: &str,
    requested: &str,
) -> Result<SnapshotDestinationCleanup, SnapshotDestinationError> {
    let parsed = parse_snapshot_destination(runtime_dir, vm_id, requested)?;
    let canonical_runtime = absolute_clean_path(runtime_dir, "runtime dir")
        .map_err(SnapshotDestinationError::Invalid)?;
    let runtime_fd = match open_dir_chain_detailed(&canonical_runtime) {
        Ok(fd) => fd,
        Err(DirOpenError::NotFound) => return Ok(SnapshotDestinationCleanup::Missing),
        Err(DirOpenError::Invalid(reason)) => {
            return Err(SnapshotDestinationError::Invalid(format!(
                "runtime dir: {reason}"
            )))
        }
        Err(DirOpenError::Io(error)) => {
            return Err(SnapshotDestinationError::Io(format!(
                "runtime dir is unavailable: {error}"
            )))
        }
    };
    let Some(vms_fd) = open_existing_child_dir_for_cleanup(&runtime_fd, "vms", "vms root")? else {
        return Ok(SnapshotDestinationCleanup::Missing);
    };
    let Some(vm_dir_fd) = open_existing_child_dir_for_cleanup(&vms_fd, vm_id, "vm runtime dir")?
    else {
        return Ok(SnapshotDestinationCleanup::Missing);
    };
    let Some(snapshots_fd) =
        open_existing_child_dir_for_cleanup(&vm_dir_fd, "snapshots", "snapshot root")?
    else {
        return Ok(SnapshotDestinationCleanup::Missing);
    };
    let leaf_name = parsed.leaf_name;
    let leaf_stat =
        match fstatat_nofollow(snapshots_fd.as_raw_fd(), &leaf_name).map_err(|error| {
            SnapshotDestinationError::Io(format!(
                "cannot inspect snapshot destination {leaf_name:?}: {error}"
            ))
        })? {
            Some(stat) => stat,
            None => return Ok(SnapshotDestinationCleanup::Missing),
        };
    if !stat_is_type(&leaf_stat, libc::S_IFDIR) {
        return Ok(SnapshotDestinationCleanup::Preserved);
    }
    let leaf_fd = match openat_dir_child_raw(snapshots_fd.as_raw_fd(), &leaf_name) {
        Ok(fd) => fd,
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => {
            return Ok(SnapshotDestinationCleanup::Missing)
        }
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::ELOOP) | Some(libc::ENOTDIR)
            ) =>
        {
            return Ok(SnapshotDestinationCleanup::Preserved)
        }
        Err(error) => {
            return Err(SnapshotDestinationError::Io(format!(
                "cannot open snapshot destination {leaf_name:?}: {error}"
            )))
        }
    };
    let entries = read_confined_dir_names_fd(leaf_fd.as_raw_fd()).map_err(|reason| {
        SnapshotDestinationError::Io(format!(
            "cannot enumerate snapshot destination {leaf_name:?}: {reason}"
        ))
    })?;
    if !entries.is_empty() {
        return Ok(SnapshotDestinationCleanup::Preserved);
    }
    // Re-check the name still resolves to the same real directory before
    // unlinking. A raced replacement is preserved rather than removed.
    match fstatat_nofollow(snapshots_fd.as_raw_fd(), &leaf_name) {
        Ok(Some(current))
            if stat_is_type(&current, libc::S_IFDIR)
                && current.st_dev == leaf_stat.st_dev
                && current.st_ino == leaf_stat.st_ino => {}
        Ok(Some(_)) | Ok(None) => return Ok(SnapshotDestinationCleanup::Preserved),
        Err(error) => {
            return Err(SnapshotDestinationError::Io(format!(
                "cannot re-inspect snapshot destination {leaf_name:?}: {error}"
            )))
        }
    }
    drop(leaf_fd);
    let cname = cstring_name(&leaf_name)
        .map_err(|error| SnapshotDestinationError::Invalid(format!("leaf name: {error}")))?;
    // SAFETY: `snapshots_fd` is a live directory fd, `cname` is a
    // NUL-terminated single entry name, and `AT_REMOVEDIR` removes only an
    // empty directory entry without following any symlink. The kernel
    // refuses a non-empty or replaced-non-directory leaf.
    let rc =
        unsafe { libc::unlinkat(snapshots_fd.as_raw_fd(), cname.as_ptr(), libc::AT_REMOVEDIR) };
    if rc == 0 {
        let _ = snapshots_fd.sync_all();
        return Ok(SnapshotDestinationCleanup::Removed);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ENOENT) => Ok(SnapshotDestinationCleanup::Missing),
        Some(libc::ENOTEMPTY) | Some(libc::EEXIST) | Some(libc::ENOTDIR) => {
            Ok(SnapshotDestinationCleanup::Preserved)
        }
        _ => Err(SnapshotDestinationError::Io(format!(
            "cannot remove empty snapshot destination {leaf_name:?}: {error}"
        ))),
    }
}

struct PinnedSnapshot {
    canonical_path: PathBuf,
    canonical_vm_dir: PathBuf,
    vm_dir_fd: File,
    leaf_fd: File,
}

fn pin_confined_snapshot(
    runtime_dir: &Path,
    vm_id: &str,
    requested: &str,
) -> Result<PinnedSnapshot, String> {
    if !is_safe_vm_id(vm_id) {
        return Err("unsafe vm_id for snapshot restore".to_string());
    }
    let runtime_fd = open_dir_path_no_follow(runtime_dir, "runtime dir")?;
    let canonical_runtime = absolute_clean_path(runtime_dir, "runtime dir")?;
    let vms_fd = openat_child_dir_no_follow(runtime_fd.as_raw_fd(), "vms", "vms root")?;
    let vm_dir_fd = openat_child_dir_no_follow(vms_fd.as_raw_fd(), vm_id, "vm runtime dir")?;
    let snapshots_fd =
        openat_child_dir_no_follow(vm_dir_fd.as_raw_fd(), "snapshots", "snapshot root")?;
    let canonical_vm_dir = canonical_runtime.join("vms").join(vm_id);
    let canonical_root = canonical_vm_dir.join("snapshots");

    let requested_path = validate_clean_snapshot_request(requested)?;
    let leaf_name = if requested_path.is_absolute() {
        let parent = requested_path
            .parent()
            .ok_or_else(|| "snapshot_path has no parent directory".to_string())?;
        if parent != canonical_root {
            return Err(
                "absolute snapshot_path must be directly under the snapshot root".to_string(),
            );
        }
        requested_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "snapshot_path must end in a snapshot directory name".to_string())?
            .to_string()
    } else {
        requested_path
            .to_str()
            .ok_or_else(|| "relative snapshot_path must be valid UTF-8".to_string())?
            .to_string()
    };
    if !is_safe_vm_id(&leaf_name) {
        return Err("snapshot_path leaf name is unsafe".to_string());
    }
    let leaf_fd =
        openat_child_dir_no_follow(snapshots_fd.as_raw_fd(), &leaf_name, "snapshot directory")?;
    let leaf_metadata = leaf_fd
        .metadata()
        .map_err(|e| format!("cannot stat snapshot directory: {e}"))?;
    if !leaf_metadata.is_dir() {
        return Err("snapshot leaf must be a directory".to_string());
    }
    Ok(PinnedSnapshot {
        canonical_path: canonical_root.join(&leaf_name),
        canonical_vm_dir,
        vm_dir_fd,
        leaf_fd,
    })
}

fn read_snapshot_artifact(
    leaf_fd: RawFd,
    name: &str,
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    read_named_regular_file(leaf_fd, name, max_bytes, label)
}

fn validate_snapshot_artifacts(
    config_bytes: &[u8],
    state_bytes: &[u8],
) -> Result<serde_json::Value, String> {
    let config = parse_strict_json(config_bytes, "snapshot config.json")?;
    if !config.is_object() {
        return Err("snapshot config.json must be a JSON object".to_string());
    }
    let state = parse_strict_json(state_bytes, "snapshot state.json")?;
    if state.is_null() {
        return Err("snapshot state.json must describe snapshot state".to_string());
    }
    Ok(config)
}

/// Result of inspecting confined snapshot artifacts through pinned fds.
#[derive(Debug, Clone, PartialEq)]
pub struct InspectedSnapshot {
    pub canonical_path: PathBuf,
    pub config: serde_json::Value,
}

/// Resolve and validate all three snapshot artifacts under
/// `{runtime_dir}/vms/{vm_id}/snapshots` entirely through pinned, no-follow
/// directory descriptors and return the canonical snapshot path plus its
/// strict-parsed config.
pub fn inspect_confined_snapshot(
    runtime_dir: &Path,
    vm_id: &str,
    requested: &str,
) -> Result<InspectedSnapshot, String> {
    let pinned = pin_confined_snapshot(runtime_dir, vm_id, requested)?;
    let config_bytes = read_snapshot_artifact(
        pinned.leaf_fd.as_raw_fd(),
        SNAPSHOT_CONFIG_FILE,
        MAX_SNAPSHOT_JSON_BYTES,
        "snapshot config.json",
    )?;
    let state_bytes = read_snapshot_artifact(
        pinned.leaf_fd.as_raw_fd(),
        SNAPSHOT_STATE_FILE,
        MAX_SNAPSHOT_JSON_BYTES,
        "snapshot state.json",
    )?;
    let config = validate_snapshot_artifacts(&config_bytes, &state_bytes)?;
    let memory_ranges_max = snapshot_memory_ranges_max_bytes(&config_bytes)?;
    validate_named_regular_file(
        pinned.leaf_fd.as_raw_fd(),
        SNAPSHOT_MEMORY_RANGES_FILE,
        memory_ranges_max,
        "snapshot memory-ranges",
    )?;
    Ok(InspectedSnapshot {
        canonical_path: pinned.canonical_path,
        config,
    })
}

/// Resolve the confined snapshot directory through pinned no-follow directory
/// descriptors and return its canonical path without reading any artifact.
/// This lets callers reject marker/path mismatches before validating or
/// staging snapshot contents.
pub fn resolve_confined_snapshot_path(
    runtime_dir: &Path,
    vm_id: &str,
    requested: &str,
) -> Result<PathBuf, String> {
    pin_confined_snapshot(runtime_dir, vm_id, requested).map(|pinned| pinned.canonical_path)
}

/// Resolve and validate the confined snapshot directory, returning only its
/// canonical path. Thin wrapper around [`inspect_confined_snapshot`].
pub fn resolve_confined_snapshot(
    runtime_dir: &Path,
    vm_id: &str,
    requested: &str,
) -> Result<PathBuf, String> {
    inspect_confined_snapshot(runtime_dir, vm_id, requested).map(|snapshot| snapshot.canonical_path)
}

/// Read and parse a snapshot directory's `config.json` via no-follow directory
/// traversal and an fd-relative bounded read with strict duplicate-key
/// detection.
pub fn read_snapshot_config_json(snapshot_dir: &Path) -> Result<serde_json::Value, String> {
    let dir_fd = open_dir_path_no_follow(snapshot_dir, "snapshot directory")?;
    let config_bytes = read_named_regular_file(
        dir_fd.as_raw_fd(),
        SNAPSHOT_CONFIG_FILE,
        MAX_SNAPSHOT_JSON_BYTES,
        "snapshot config.json",
    )?;
    let value = parse_strict_json(&config_bytes, "snapshot config.json")?;
    if !value.is_object() {
        return Err("snapshot config.json must be a JSON object".to_string());
    }
    Ok(value)
}

/// Read and strict-parse the persisted authorized `vm-config.json` under a
/// no-follow-traversed `vm_dir`, requiring a JSON object.
pub fn read_vm_config_json(vm_dir: &Path) -> Result<serde_json::Value, String> {
    let dir_fd = open_dir_path_no_follow(vm_dir, "vm runtime dir")?;
    let bytes = read_named_regular_file(
        dir_fd.as_raw_fd(),
        "vm-config.json",
        MAX_SNAPSHOT_JSON_BYTES,
        "persisted vm-config.json",
    )?;
    let value = parse_strict_json(&bytes, "persisted vm-config.json")?;
    if !value.is_object() {
        return Err("persisted vm-config.json must be a JSON object".to_string());
    }
    Ok(value)
}

/// Outcome of a confined stale-socket cleanup attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfinedSocketCleanup {
    /// The leaf existed as a Unix socket and was unlinked.
    Removed,
    /// No entry existed at the path (including a missing parent directory).
    Missing,
    /// An entry existed, but it was not a socket; it was left untouched.
    NotSocket,
}

/// Outcome of a confined regular-file cleanup attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfinedRegularFileCleanup {
    /// The entry existed as a regular file and was unlinked.
    Removed,
    /// No entry existed with that name.
    Missing,
    /// An entry existed, but was not a regular file; it was left untouched.
    NotRegular,
}

/// Stage-aware failure from [`ConfinedVmDir::write_file_atomic_staged`].
#[derive(Debug)]
pub(crate) enum ConfinedAtomicWriteError {
    /// The destination was not replaced; the previous entry (if any) is intact.
    BeforeRename(io::Error),
    /// The atomic rename replaced the destination; directory durability is
    /// uncertain.
    AfterRename(io::Error),
}

impl ConfinedAtomicWriteError {
    fn into_io(self) -> io::Error {
        match self {
            Self::BeforeRename(error) | Self::AfterRename(error) => error,
        }
    }
}

/// A pinned, no-follow handle to a VM runtime directory plus its clean
/// canonical path. All helper operations are resolved relative to the held
/// directory fd, so a symlink swapped in on an ancestor path after opening
/// cannot redirect cleanup or pidfile I/O.
#[derive(Debug)]
pub struct ConfinedVmDir {
    dir_fd: File,
    canonical_path: PathBuf,
}

/// Bound for the numeric `ch.pid` file; a legitimate pid is at most 20 digits.
const MAX_PID_FILE_BYTES: u64 = 64;

impl ConfinedVmDir {
    /// Open `vm_dir` component-by-component with no-follow directory opens.
    pub fn open(vm_dir: &Path) -> Result<Self, String> {
        let dir_fd = open_dir_path_no_follow(vm_dir, "vm runtime dir")?;
        let canonical_path = absolute_clean_path(vm_dir, "vm runtime dir")?;
        Ok(Self {
            dir_fd,
            canonical_path,
        })
    }

    /// Clean absolute path of the pinned VM runtime directory.
    pub fn canonical_path(&self) -> &Path {
        &self.canonical_path
    }

    /// Remove a stale Unix-domain socket confined under the pinned vm dir.
    ///
    /// Rejects paths outside the canonical vm dir and any symlink or
    /// non-directory ancestor. The leaf is lstat'ed with `AT_SYMLINK_NOFOLLOW`
    /// and removed only when it is `S_IFSOCK`; regular files, directories, and
    /// symlinks are never unlinked (a symlink leaf is rejected as invalid).
    pub fn remove_unix_socket(&self, socket_path: &Path) -> Result<ConfinedSocketCleanup, String> {
        let socket_text = socket_path
            .to_str()
            .ok_or_else(|| "socket path must be valid UTF-8".to_string())?;
        if !is_clean_absolute_path(socket_text) {
            return Err(format!(
                "socket path {socket_text:?} must be a clean absolute path"
            ));
        }
        let clean = absolute_clean_path(socket_path, "socket path")?;
        let suffix = clean.strip_prefix(&self.canonical_path).map_err(|_| {
            format!(
                "socket path {} is outside the vm runtime dir {}",
                socket_path.display(),
                self.canonical_path.display()
            )
        })?;
        let mut components: Vec<&str> = Vec::new();
        for component in suffix.components() {
            match component {
                Component::Normal(part) => components.push(part.to_str().ok_or_else(|| {
                    format!("socket path {} is not valid UTF-8", socket_path.display())
                })?),
                _ => {
                    return Err(format!(
                        "socket path {} contains an invalid component",
                        socket_path.display()
                    ));
                }
            }
        }
        if components.is_empty() {
            return Err(format!(
                "socket path {} must name an entry under the vm runtime dir",
                socket_path.display()
            ));
        }
        let last_index = components.len() - 1;
        let mut opened_dirs: Vec<File> = Vec::new();
        let mut parent_fd = self.dir_fd.as_raw_fd();
        for name in &components[..last_index] {
            match openat_dir_child_raw(parent_fd, name) {
                Ok(next) => {
                    parent_fd = next.as_raw_fd();
                    opened_dirs.push(next);
                }
                Err(error) if error.raw_os_error() == Some(libc::ENOENT) => {
                    return Ok(ConfinedSocketCleanup::Missing);
                }
                Err(error)
                    if matches!(
                        error.raw_os_error(),
                        Some(libc::ELOOP) | Some(libc::ENOTDIR)
                    ) =>
                {
                    return Err(format!(
                        "socket path {} traverses a symlink or non-directory component",
                        socket_path.display()
                    ));
                }
                Err(error) => {
                    return Err(format!(
                        "cannot verify socket path {}: {error}",
                        socket_path.display()
                    ));
                }
            }
        }
        let leaf = components[last_index];
        match fstatat_nofollow(parent_fd, leaf) {
            Ok(None) => Ok(ConfinedSocketCleanup::Missing),
            Ok(Some(stat)) => {
                if stat_is_type(&stat, libc::S_IFLNK) {
                    return Err(format!(
                        "socket path {} leaf must not be a symlink",
                        socket_path.display()
                    ));
                }
                if !stat_is_type(&stat, libc::S_IFSOCK) {
                    return Ok(ConfinedSocketCleanup::NotSocket);
                }
                let cname =
                    cstring_name(leaf).map_err(|e| format!("socket path leaf is invalid: {e}"))?;
                // SAFETY: `parent_fd` is a live directory fd and `cname` is a
                // NUL-terminated single entry name; unlinkat removes only the
                // already-validated socket entry without following links.
                let rc = unsafe { libc::unlinkat(parent_fd, cname.as_ptr(), 0) };
                if rc != 0 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() == Some(libc::ENOENT) {
                        return Ok(ConfinedSocketCleanup::Missing);
                    }
                    return Err(format!(
                        "cannot remove stale socket {}: {error}",
                        socket_path.display()
                    ));
                }
                Ok(ConfinedSocketCleanup::Removed)
            }
            Err(error) => Err(format!(
                "cannot verify socket path {}: {error}",
                socket_path.display()
            )),
        }
    }

    /// Read a bounded regular file relative to the pinned directory.
    ///
    /// Returns `Ok(None)` when the leaf is absent. A symlink, non-regular
    /// file, oversized file, or unreadable entry fails closed.
    pub fn read_bounded_file(
        &self,
        name: &str,
        max_bytes: u64,
        label: &str,
    ) -> Result<Option<Vec<u8>>, String> {
        match fstatat_nofollow(self.dir_fd.as_raw_fd(), name) {
            Ok(None) => return Ok(None),
            Ok(Some(stat)) => {
                if stat_is_type(&stat, libc::S_IFLNK) {
                    return Err(format!("{label} must not be a symlink"));
                }
                if !stat_is_type(&stat, libc::S_IFREG) {
                    return Err(format!("{label} must be a regular file"));
                }
            }
            Err(error) => return Err(format!("cannot inspect {label}: {error}")),
        }
        read_named_regular_file(self.dir_fd.as_raw_fd(), name, max_bytes, label).map(Some)
    }

    /// Read `name` as a bounded numeric pidfile relative to the pinned dir,
    /// never following a symlink leaf or reading unbounded content.
    pub fn read_pid_file(&self, name: &str) -> Option<u32> {
        let cname = cstring_name(name).ok()?;
        // SAFETY: `dir_fd` is a live directory fd and `cname` is
        // NUL-terminated; O_NOFOLLOW refuses a symlink leaf.
        let fd = unsafe {
            libc::openat(
                self.dir_fd.as_raw_fd(),
                cname.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            )
        };
        if fd < 0 {
            return None;
        }
        // SAFETY: `openat` returned a fresh owned descriptor transferred once.
        let file = unsafe { File::from_raw_fd(fd) };
        let metadata = file.metadata().ok()?;
        if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
            return None;
        }
        if metadata.len() > MAX_PID_FILE_BYTES {
            return None;
        }
        let mut raw = String::new();
        let mut limited = (&file).take(MAX_PID_FILE_BYTES + 1);
        limited.read_to_string(&mut raw).ok()?;
        if raw.len() as u64 > MAX_PID_FILE_BYTES {
            return None;
        }
        raw.trim().parse::<u32>().ok()
    }

    /// Atomically write `pid` to `name` relative to the pinned dir via
    /// `openat`+`renameat`. A pre-existing symlink entry is replaced itself,
    /// never followed.
    pub fn write_pid_file_atomic(&self, name: &str, pid: u32) -> io::Result<()> {
        self.write_file_atomic(name, pid.to_string().as_bytes())
    }

    /// Atomically write `contents` to `name` relative to the pinned dir via
    /// `openat`+`renameat`. A pre-existing symlink entry is replaced itself,
    /// never followed.
    pub fn write_file_atomic(&self, name: &str, contents: &[u8]) -> io::Result<()> {
        self.write_file_atomic_staged(name, contents)
            .map_err(ConfinedAtomicWriteError::into_io)
    }

    /// Like [`Self::write_file_atomic`], but preserves whether the failure
    /// occurred before or after the atomic rename so callers can distinguish a
    /// definite pre-commit failure from durability-uncertain post-commit
    /// state.
    pub(crate) fn write_file_atomic_staged(
        &self,
        name: &str,
        contents: &[u8],
    ) -> Result<(), ConfinedAtomicWriteError> {
        let leaf_c = cstring_name(name).map_err(ConfinedAtomicWriteError::BeforeRename)?;
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_name = format!(".{name}.{}.{}.tmp", std::process::id(), counter);
        let temp_c = cstring_name(&temp_name).map_err(ConfinedAtomicWriteError::BeforeRename)?;
        // SAFETY: `dir_fd` is a live directory fd and `temp_c` is
        // NUL-terminated; O_CREAT|O_EXCL|O_NOFOLLOW creates a fresh private
        // file relative to it.
        let fd = unsafe {
            libc::openat(
                self.dir_fd.as_raw_fd(),
                temp_c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600u32,
            )
        };
        if fd < 0 {
            return Err(ConfinedAtomicWriteError::BeforeRename(
                io::Error::last_os_error(),
            ));
        }
        // SAFETY: `openat` returned a fresh owned descriptor transferred once.
        let mut temp = unsafe { File::from_raw_fd(fd) };
        let write_result = (|| -> io::Result<()> {
            temp.write_all(contents)?;
            temp.sync_all()?;
            Ok(())
        })();
        drop(temp);
        if let Err(error) = write_result {
            // SAFETY: best-effort cleanup of the temporary entry we created.
            unsafe {
                libc::unlinkat(self.dir_fd.as_raw_fd(), temp_c.as_ptr(), 0);
            }
            return Err(ConfinedAtomicWriteError::BeforeRename(error));
        }
        // SAFETY: both fds are the same live directory and both names are
        // NUL-terminated C strings valid for the call; renameat atomically
        // replaces the leaf entry itself without following a symlink leaf.
        let rc = unsafe {
            libc::renameat(
                self.dir_fd.as_raw_fd(),
                temp_c.as_ptr(),
                self.dir_fd.as_raw_fd(),
                leaf_c.as_ptr(),
            )
        };
        if rc != 0 {
            let error = io::Error::last_os_error();
            // SAFETY: best-effort cleanup of the temporary entry we created.
            unsafe {
                libc::unlinkat(self.dir_fd.as_raw_fd(), temp_c.as_ptr(), 0);
            }
            return Err(ConfinedAtomicWriteError::BeforeRename(error));
        }
        self.dir_fd
            .sync_all()
            .map_err(ConfinedAtomicWriteError::AfterRename)
    }

    /// Remove `name` only when the leaf is a regular file; missing entries and
    /// symlinks/non-regular leaves are left untouched and never followed.
    pub fn remove_regular_file_if_present(&self, name: &str) -> Result<(), String> {
        self.remove_regular_file_checked(name).map(|_| ())
    }

    /// Like [`Self::remove_regular_file_if_present`], but reports whether the
    /// entry was removed, absent, or a non-regular entry that was preserved.
    pub fn remove_regular_file_checked(
        &self,
        name: &str,
    ) -> Result<ConfinedRegularFileCleanup, String> {
        match fstatat_nofollow(self.dir_fd.as_raw_fd(), name)
            .map_err(|e| format!("cannot stat {name}: {e}"))?
        {
            None => Ok(ConfinedRegularFileCleanup::Missing),
            Some(stat) if stat_is_type(&stat, libc::S_IFREG) => {
                let cname = cstring_name(name).map_err(|e| format!("{name} is invalid: {e}"))?;
                // SAFETY: `dir_fd` is a live directory fd and `cname` is a
                // NUL-terminated single entry name; unlinkat removes only the
                // validated regular-file entry.
                let rc = unsafe { libc::unlinkat(self.dir_fd.as_raw_fd(), cname.as_ptr(), 0) };
                if rc != 0 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() == Some(libc::ENOENT) {
                        return Ok(ConfinedRegularFileCleanup::Missing);
                    }
                    return Err(format!("cannot remove {name}: {error}"));
                }
                Ok(ConfinedRegularFileCleanup::Removed)
            }
            Some(_) => Ok(ConfinedRegularFileCleanup::NotRegular),
        }
    }

    /// List direct child staging directories by name using the pinned dir fd.
    /// Symlinks and non-directory entries with the staging prefix are ignored
    /// (never followed or removed).
    pub fn list_restore_staging_dirs(&self) -> Result<Vec<String>, String> {
        let names = self.read_confined_dir_names(self.dir_fd.as_raw_fd())?;
        let mut out = Vec::new();
        for name in names {
            if !name.starts_with(".restore-staging-") {
                continue;
            }
            match fstatat_nofollow(self.dir_fd.as_raw_fd(), &name) {
                Ok(Some(stat)) if stat_is_type(&stat, libc::S_IFDIR) => out.push(name),
                Ok(Some(_)) | Ok(None) => {}
                Err(error) if error.raw_os_error() == Some(libc::ENOENT) => {}
                Err(error) => {
                    return Err(format!("cannot inspect staging entry {name:?}: {error}"));
                }
            }
        }
        out.sort();
        Ok(out)
    }

    fn read_confined_dir_names(&self, dir_fd: RawFd) -> Result<Vec<String>, String> {
        read_confined_dir_names_fd(dir_fd)
    }

    /// Remove one staging directory only when every entry inside it is one of
    /// the known snapshot artifact regular files (or the directory is empty).
    /// Returns `Ok(false)` when unexpected entries or invalid file types are
    /// present so the directory is preserved untouched.
    fn remove_unreferenced_staging_dir(&self, name: &str) -> Result<bool, String> {
        let dir_fd = match openat_dir_child_raw(self.dir_fd.as_raw_fd(), name) {
            Ok(dir_fd) => dir_fd,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(false),
            Err(error) => {
                return Err(format!(
                    "cannot open unreferenced staging directory {name:?}: {error}"
                ))
            }
        };
        let entries = self.read_confined_dir_names(dir_fd.as_raw_fd())?;
        for entry in &entries {
            let known = SNAPSHOT_ARTIFACTS
                .iter()
                .any(|(artifact, _, _)| artifact == entry);
            if !known {
                return Ok(false);
            }
            match fstatat_nofollow(dir_fd.as_raw_fd(), entry) {
                Ok(Some(stat)) if stat_is_type(&stat, libc::S_IFREG) => {}
                Ok(Some(_)) => return Ok(false),
                Ok(None) => {}
                Err(error) => {
                    return Err(format!(
                        "cannot inspect staged entry {entry:?} in {name:?}: {error}"
                    ))
                }
            }
        }
        for (artifact, _, _) in SNAPSHOT_ARTIFACTS {
            if !entries.iter().any(|entry| entry == artifact) {
                continue;
            }
            let cname = cstring_name(artifact).map_err(|e| format!("{artifact} invalid: {e}"))?;
            // SAFETY: `dir_fd` is a live staging directory fd and `cname` is
            // NUL-terminated; unlinkat removes only this already-validated
            // regular-file entry without following links.
            let rc = unsafe { libc::unlinkat(dir_fd.as_raw_fd(), cname.as_ptr(), 0) };
            if rc != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ENOENT) {
                    return Err(format!(
                        "cannot remove unreferenced staged artifact {artifact}: {error}"
                    ));
                }
            }
        }
        let _ = dir_fd.sync_all();
        drop(dir_fd);
        let cname = cstring_name(name).map_err(|e| format!("staging leaf invalid: {e}"))?;
        // SAFETY: `self.dir_fd` is a live directory fd and `cname` is
        // NUL-terminated; AT_REMOVEDIR removes only the verified empty staging
        // directory entry.
        let rc =
            unsafe { libc::unlinkat(self.dir_fd.as_raw_fd(), cname.as_ptr(), libc::AT_REMOVEDIR) };
        if rc != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ENOENT) {
                return Ok(false);
            }
            return Err(format!(
                "cannot remove unreferenced staging directory {name:?}: {error}"
            ));
        }
        let _ = self.dir_fd.sync_all();
        Ok(true)
    }

    /// Remove unreferenced `.restore-staging-*` directories beneath this
    /// pinned VM runtime directory. Names in `referenced` (leaf names owned
    /// by a durable pin) are preserved; unexpected contents/symlinks are
    /// preserved untouched. Only safe directories whose contents are a subset
    /// of the three known snapshot artifacts are removed.
    pub fn cleanup_unreferenced_staging(
        &self,
        referenced: &BTreeSet<String>,
    ) -> Result<Vec<String>, String> {
        let mut removed = Vec::new();
        for name in self.list_restore_staging_dirs()? {
            if referenced.contains(&name) {
                continue;
            }
            if self.remove_unreferenced_staging_dir(&name)? {
                removed.push(name);
            }
        }
        Ok(removed)
    }

    /// Remove a retained private restore staging directory by its exact
    /// confined path: it must be a single child of this VM runtime dir with
    /// the `.restore-staging-` prefix. Only the three known snapshot artifact
    /// names are unlinked before the directory entry is removed; never
    /// recursive and never follows links.
    pub fn remove_retained_staging(&self, staging_path: &Path) -> Result<(), String> {
        let staging_text = staging_path
            .to_str()
            .ok_or_else(|| "staging path must be valid UTF-8".to_string())?;
        if !is_clean_absolute_path(staging_text) {
            return Err(format!(
                "staging path {staging_text:?} must be a clean absolute path"
            ));
        }
        let clean = absolute_clean_path(staging_path, "staging path")?;
        let suffix = clean.strip_prefix(&self.canonical_path).map_err(|_| {
            format!(
                "staging path {} is outside the vm runtime dir {}",
                staging_path.display(),
                self.canonical_path.display()
            )
        })?;
        let mut components = suffix.components();
        let leaf = match (components.next(), components.next()) {
            (Some(Component::Normal(name)), None) => name
                .to_str()
                .ok_or_else(|| "staging path leaf is not valid UTF-8".to_string())?,
            _ => {
                return Err(format!(
                    "staging path {} must be a direct child of the vm runtime dir",
                    staging_path.display()
                ))
            }
        };
        if !leaf.starts_with(".restore-staging-") {
            return Err(format!(
                "refusing to remove non-restore-staging directory {leaf:?}"
            ));
        }
        let dir_fd = match openat_dir_child_raw(self.dir_fd.as_raw_fd(), leaf) {
            Ok(dir_fd) => dir_fd,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::ELOOP) | Some(libc::ENOTDIR)
                ) =>
            {
                return Err(format!(
                    "staging path {} is a symlink or not a directory",
                    staging_path.display()
                ))
            }
            Err(error) => {
                return Err(format!(
                    "cannot open staging directory {}: {error}",
                    staging_path.display()
                ))
            }
        };
        for (name, _max, _label) in SNAPSHOT_ARTIFACTS {
            let cname = cstring_name(name).map_err(|e| format!("{name} is invalid: {e}"))?;
            // SAFETY: `dir_fd` is a live staging directory fd and `cname` is
            // NUL-terminated; unlinkat removes only this known entry.
            let rc = unsafe { libc::unlinkat(dir_fd.as_raw_fd(), cname.as_ptr(), 0) };
            if rc != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ENOENT) {
                    return Err(format!("cannot remove staged artifact {name}: {error}"));
                }
            }
        }
        let _ = dir_fd.sync_all();
        drop(dir_fd);
        let cname = cstring_name(leaf).map_err(|e| format!("staging leaf is invalid: {e}"))?;
        // SAFETY: `dir_fd` on self is live and `cname` is NUL-terminated;
        // AT_REMOVEDIR removes only the now-empty known staging entry.
        let rc =
            unsafe { libc::unlinkat(self.dir_fd.as_raw_fd(), cname.as_ptr(), libc::AT_REMOVEDIR) };
        if rc != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ENOENT) {
                return Err(format!(
                    "cannot remove staging directory {}: {error}",
                    staging_path.display()
                ));
            }
        }
        self.dir_fd
            .sync_all()
            .map_err(|e| format!("cannot fsync vm runtime dir: {e}"))
    }
}

/// Private staging directory handle. Cleanup only removes the three known
/// artifact names relative to the held staging directory fd and then removes
/// the known staging directory entry relative to the pinned vm dir fd; it
/// never follows links or recurses.
#[derive(Debug)]
struct StagingHandle {
    vm_dir_fd: File,
    staging_dir_fd: File,
    staging_name: String,
}

impl StagingHandle {
    fn cleanup(&self) {
        let dir_fd = self.staging_dir_fd.as_raw_fd();
        for (name, _max, _label) in SNAPSHOT_ARTIFACTS {
            let Ok(cname) = cstring_name(name) else {
                continue;
            };
            // SAFETY: `dir_fd` is a live directory fd and `cname` is
            // NUL-terminated; unlinkat removes only this known entry.
            let rc = unsafe { libc::unlinkat(dir_fd, cname.as_ptr(), 0) };
            if rc != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ENOENT) {
                    tracing::warn!(
                        error = %error,
                        name,
                        "failed to remove staged snapshot artifact"
                    );
                }
            }
        }
        let _ = self.staging_dir_fd.sync_all();
        let Ok(cname) = cstring_name(&self.staging_name) else {
            return;
        };
        // SAFETY: `vm_dir_fd` is the live pinned parent directory fd and
        // `cname` is a NUL-terminated single entry name; AT_REMOVEDIR removes
        // only that staging directory entry, never recursively.
        let rc = unsafe {
            libc::unlinkat(
                self.vm_dir_fd.as_raw_fd(),
                cname.as_ptr(),
                libc::AT_REMOVEDIR,
            )
        };
        if rc != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ENOENT) {
                tracing::warn!(
                    error = %error,
                    staging_name = %self.staging_name,
                    "failed to remove staged snapshot directory"
                );
            }
        }
    }
}

/// Verified content fingerprints for a private staged snapshot.
///
/// Both lists describe the same bytes: each fingerprint is derived only after
/// the staged artifact copy has been verified against its pinned source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedSnapshotFingerprints {
    pub canonical: Vec<chv_common::restore_pin::SnapshotFileFingerprint>,
    pub staging: Vec<chv_common::restore_pin::SnapshotFileFingerprint>,
}

/// Agent-owned private copy of the three snapshot artifacts ready for a fresh
/// VMM restore. `cleanup` (also invoked on drop) removes only the staging
/// directory and its three known artifact files.
#[derive(Debug)]
pub struct StagedSnapshot {
    pub canonical_path: PathBuf,
    pub staging_path: PathBuf,
    pub config: serde_json::Value,
    /// Present only when staging was requested with verified fingerprints.
    pub fingerprints: Option<StagedSnapshotFingerprints>,
    cleanup_state: Mutex<Option<StagingHandle>>,
}

impl StagedSnapshot {
    /// Keep the private staging copy on disk after this handle drops so an
    /// active OnDemand restore keeps its backing files. Cleanup is later
    /// performed through the durable pin after proven VMM teardown.
    pub fn retain(&self) {
        let mut guard = self
            .cleanup_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.take();
    }

    /// Idempotent best-effort cleanup of the private staging copy.
    pub fn cleanup(&self) {
        let mut guard = self
            .cleanup_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(handle) = guard.take() {
            handle.cleanup();
        }
    }
}

impl Drop for StagedSnapshot {
    fn drop(&mut self) {
        self.cleanup();
    }
}

const STAGE_COPY_CHUNK_BYTES: usize = 64 * 1024;

fn create_exclusive_staged_file(dir_fd: RawFd, name: &str, label: &str) -> Result<File, String> {
    let cname = cstring_name(name).map_err(|e| format!("{label} name is invalid: {e}"))?;
    // SAFETY: `dir_fd` is a live private directory fd and `cname` is
    // NUL-terminated; O_CREAT|O_EXCL|O_NOFOLLOW creates a fresh exclusive file.
    let fd = unsafe {
        libc::openat(
            dir_fd,
            cname.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600u32,
        )
    };
    if fd < 0 {
        return Err(format!(
            "cannot create staged {label}: {}",
            io::Error::last_os_error()
        ));
    }
    // SAFETY: `openat` returned a fresh owned descriptor transferred once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Stream one pinned source artifact into a fresh private staged file in
/// bounded chunks and verify the copy without ever holding the whole artifact
/// in memory. When `expected_bytes` is supplied (the already-validated small
/// JSON artifacts), verification compares the staged bytes against those
/// exact bytes; otherwise (the opaque memory-ranges artifact) it re-reads both
/// the source and staged fds in fixed-size chunks.
fn stage_artifact_streamed(
    source_dir_fd: RawFd,
    staged_dir_fd: RawFd,
    name: &str,
    max_bytes: u64,
    label: &str,
    expected_bytes: Option<&[u8]>,
    fingerprint: bool,
) -> Result<Option<chv_common::restore_pin::SnapshotFileFingerprint>, String> {
    let (mut source, source_len) = open_named_regular_file(source_dir_fd, name, max_bytes, label)?;
    if let Some(expected) = expected_bytes {
        if source_len != expected.len() as u64 {
            return Err(format!("staged {label} copy verification failed"));
        }
    }
    let mut staged = create_exclusive_staged_file(staged_dir_fd, name, label)?;
    let mut buffer = vec![0u8; STAGE_COPY_CHUNK_BYTES];
    let mut total = 0u64;
    loop {
        let read = source
            .read(&mut buffer)
            .map_err(|e| format!("cannot read {label}: {e}"))?;
        if read == 0 {
            break;
        }
        total = total
            .checked_add(read as u64)
            .ok_or_else(|| format!("{label} exceeds the {max_bytes} byte limit"))?;
        if total > max_bytes {
            return Err(format!("{label} exceeds the {max_bytes} byte limit"));
        }
        staged
            .write_all(&buffer[..read])
            .map_err(|e| format!("cannot write staged {label}: {e}"))?;
    }
    let expected_len = expected_bytes
        .map(|bytes| bytes.len() as u64)
        .unwrap_or(source_len);
    if total != expected_len {
        return Err(format!("staged {label} copy verification failed"));
    }
    staged
        .sync_all()
        .map_err(|e| format!("cannot fsync staged {label}: {e}"))?;
    staged
        .seek(SeekFrom::Start(0))
        .map_err(|e| format!("cannot seek staged {label}: {e}"))?;
    let mut fingerprint_hasher = fingerprint.then(chv_common::Sha256Hasher::new);

    if let Some(expected) = expected_bytes {
        let mut offset = 0usize;
        loop {
            let read = staged
                .read(&mut buffer)
                .map_err(|e| format!("cannot read staged {label}: {e}"))?;
            if read == 0 {
                break;
            }
            let end = offset
                .checked_add(read)
                .ok_or_else(|| format!("staged {label} copy verification failed"))?;
            if end > expected.len() || buffer[..read] != expected[offset..end] {
                return Err(format!("staged {label} copy verification failed"));
            }
            offset = end;
        }
        if offset != expected.len() {
            return Err(format!("staged {label} copy verification failed"));
        }
        if let Some(hasher) = fingerprint_hasher.as_mut() {
            hasher.update(expected);
        }
    } else {
        source
            .seek(SeekFrom::Start(0))
            .map_err(|e| format!("cannot seek {label}: {e}"))?;
        let mut source_buffer = vec![0u8; STAGE_COPY_CHUNK_BYTES];
        let mut compared = 0u64;
        loop {
            let source_read = source
                .read(&mut source_buffer)
                .map_err(|e| format!("cannot read {label}: {e}"))?;
            let staged_read = staged
                .read(&mut buffer)
                .map_err(|e| format!("cannot read staged {label}: {e}"))?;
            if source_read != staged_read || source_buffer[..source_read] != buffer[..staged_read] {
                return Err(format!("staged {label} copy verification failed"));
            }
            if source_read == 0 {
                break;
            }
            if let Some(hasher) = fingerprint_hasher.as_mut() {
                hasher.update(&buffer[..staged_read]);
            }
            compared = compared
                .checked_add(source_read as u64)
                .ok_or_else(|| format!("{label} exceeds the {max_bytes} byte limit"))?;
            if compared > max_bytes {
                return Err(format!("{label} exceeds the {max_bytes} byte limit"));
            }
        }
        if compared != total {
            return Err(format!("staged {label} copy verification failed"));
        }
    }
    staged
        .set_permissions(fs::Permissions::from_mode(0o400))
        .map_err(|e| format!("cannot chmod staged {label}: {e}"))?;
    Ok(
        fingerprint_hasher.map(|hasher| chv_common::restore_pin::SnapshotFileFingerprint {
            name: name.to_string(),
            size: expected_len,
            sha256: hasher.finalize_hex(),
        }),
    )
}

fn make_staging_dir(vm_dir_fd: RawFd) -> Result<(File, String), String> {
    for _ in 0..128 {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(".restore-staging-{}.{}", std::process::id(), counter);
        let cname = cstring_name(&name).map_err(|e| format!("staging name is invalid: {e}"))?;
        // SAFETY: `vm_dir_fd` is a live pinned vm directory fd and `cname` is
        // NUL-terminated; mkdirat creates a new directory entry mode 0700.
        let rc = unsafe { libc::mkdirat(vm_dir_fd, cname.as_ptr(), 0o700u32) };
        if rc == 0 {
            let dir = match openat_dir_child_raw(vm_dir_fd, &name) {
                Ok(dir) => dir,
                Err(error) => {
                    remove_staging_dir_entry(vm_dir_fd, &name);
                    return Err(format!("cannot open staging directory {name}: {error}"));
                }
            };
            let metadata = match dir.metadata() {
                Ok(metadata) => metadata,
                Err(error) => {
                    drop(dir);
                    remove_staging_dir_entry(vm_dir_fd, &name);
                    return Err(format!("cannot stat staging directory {name}: {error}"));
                }
            };
            if metadata.permissions().mode() & 0o077 != 0 {
                drop(dir);
                remove_staging_dir_entry(vm_dir_fd, &name);
                return Err("staging directory is not private (mode 0700)".to_string());
            }
            return Ok((dir, name));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EEXIST) {
            continue;
        }
        return Err(format!("cannot create staging directory {name}: {error}"));
    }
    Err("cannot allocate a unique staging directory".to_string())
}

fn remove_staging_dir_entry(vm_dir_fd: RawFd, name: &str) {
    let Ok(cname) = cstring_name(name) else {
        return;
    };
    // SAFETY: `vm_dir_fd` is a live directory fd and `cname` is
    // NUL-terminated; AT_REMOVEDIR best-effort removes the empty entry.
    unsafe {
        libc::unlinkat(vm_dir_fd, cname.as_ptr(), libc::AT_REMOVEDIR);
    }
}

/// Resolve a confined snapshot and copy exactly the three required artifacts
/// into a fresh private hidden staging directory under the pinned real
/// `{runtime_dir}/vms/{vm_id}` directory. Source artifacts are read only from
/// pinned source fds; staged copies are verified byte-for-byte before return.
/// Any failure removes the staging directory/files before returning.
pub fn stage_confined_snapshot(
    runtime_dir: &Path,
    vm_id: &str,
    requested: &str,
) -> Result<StagedSnapshot, String> {
    stage_confined_snapshot_impl(runtime_dir, vm_id, requested, false)
}

/// Stage a confined snapshot and also return verified content fingerprints
/// for both the canonical snapshot and the private staged copy.
///
/// The fingerprints are derived from the exact bytes already read and
/// verified during staging, so an OnDemand restore does not need a separate
/// multi-gigabyte pass over the canonical and staged `memory-ranges` files.
pub fn stage_confined_snapshot_with_fingerprints(
    runtime_dir: &Path,
    vm_id: &str,
    requested: &str,
) -> Result<StagedSnapshot, String> {
    stage_confined_snapshot_impl(runtime_dir, vm_id, requested, true)
}

fn stage_confined_snapshot_impl(
    runtime_dir: &Path,
    vm_id: &str,
    requested: &str,
    with_fingerprints: bool,
) -> Result<StagedSnapshot, String> {
    let pinned = pin_confined_snapshot(runtime_dir, vm_id, requested)?;
    // Validate the two small JSON artifacts and the memory-ranges file shape
    // before creating any staging directory; artifact bytes for memory-ranges
    // are never buffered in memory.
    let config_bytes = read_snapshot_artifact(
        pinned.leaf_fd.as_raw_fd(),
        SNAPSHOT_CONFIG_FILE,
        MAX_SNAPSHOT_JSON_BYTES,
        "snapshot config.json",
    )?;
    let state_bytes = read_snapshot_artifact(
        pinned.leaf_fd.as_raw_fd(),
        SNAPSHOT_STATE_FILE,
        MAX_SNAPSHOT_JSON_BYTES,
        "snapshot state.json",
    )?;
    validate_snapshot_artifacts(&config_bytes, &state_bytes)?;
    let memory_ranges_max = snapshot_memory_ranges_max_bytes(&config_bytes)?;
    validate_named_regular_file(
        pinned.leaf_fd.as_raw_fd(),
        SNAPSHOT_MEMORY_RANGES_FILE,
        memory_ranges_max,
        "snapshot memory-ranges",
    )?;

    let (staging_dir_fd, staging_name) = make_staging_dir(pinned.vm_dir_fd.as_raw_fd())?;
    let handle = StagingHandle {
        vm_dir_fd: pinned.vm_dir_fd,
        staging_dir_fd,
        staging_name: staging_name.clone(),
    };
    let staging_path = pinned.canonical_vm_dir.join(&staging_name);
    let result = (|| -> Result<(serde_json::Value, Option<StagedSnapshotFingerprints>), String> {
        let mut fingerprints = with_fingerprints.then(|| StagedSnapshotFingerprints {
            canonical: Vec::with_capacity(SNAPSHOT_ARTIFACTS.len()),
            staging: Vec::with_capacity(SNAPSHOT_ARTIFACTS.len()),
        });
        for (name, max_bytes, label) in SNAPSHOT_ARTIFACTS {
            let max_bytes = if name == SNAPSHOT_MEMORY_RANGES_FILE {
                memory_ranges_max
            } else {
                max_bytes
            };
            let expected = match name {
                SNAPSHOT_CONFIG_FILE => Some(config_bytes.as_slice()),
                SNAPSHOT_STATE_FILE => Some(state_bytes.as_slice()),
                _ => None,
            };
            let artifact_fingerprint = stage_artifact_streamed(
                pinned.leaf_fd.as_raw_fd(),
                handle.staging_dir_fd.as_raw_fd(),
                name,
                max_bytes,
                label,
                expected,
                with_fingerprints,
            )?;
            if let (Some(fingerprints), Some(artifact_fingerprint)) =
                (fingerprints.as_mut(), artifact_fingerprint)
            {
                fingerprints.canonical.push(artifact_fingerprint.clone());
                fingerprints.staging.push(artifact_fingerprint);
            }
        }
        handle
            .staging_dir_fd
            .sync_all()
            .map_err(|e| format!("cannot fsync staging directory: {e}"))?;
        let copied_config = read_named_regular_file(
            handle.staging_dir_fd.as_raw_fd(),
            SNAPSHOT_CONFIG_FILE,
            MAX_SNAPSHOT_JSON_BYTES,
            "snapshot config.json",
        )?;
        let config = parse_strict_json(&copied_config, "snapshot config.json")?;
        if !config.is_object() {
            return Err("snapshot config.json must be a JSON object".to_string());
        }
        Ok((config, fingerprints))
    })();
    match result {
        Ok((config, fingerprints)) => Ok(StagedSnapshot {
            canonical_path: pinned.canonical_path,
            staging_path,
            config,
            fingerprints,
            cleanup_state: Mutex::new(Some(handle)),
        }),
        Err(error) => {
            handle.cleanup();
            remove_staging_dir_entry(handle.vm_dir_fd.as_raw_fd(), &handle.staging_name);
            Err(error)
        }
    }
}

// ---------------------------------------------------------------------------
// Strict snapshot config allowlist normalization
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigSource {
    Snapshot,
    Persisted,
}

const UNSUPPORTED_SECTIONS: &[&str] = &[
    "rate_limit_groups",
    "generic_vhost_user",
    "fs",
    "pmem",
    "devices",
    "user_devices",
    "vdpa",
    "numa",
    "rtc",
    "pci_segments",
    "landlock_rules",
    "pvmemcontrol",
    "ivshmem",
];

fn as_object<'a>(
    value: &'a serde_json::Value,
    path: &str,
) -> Result<&'a serde_json::Map<String, serde_json::Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{path} must be a JSON object"))
}

fn reject_unknown_keys(
    object: &serde_json::Map<String, serde_json::Value>,
    allowed: &[&str],
    path: &str,
) -> Result<(), String> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("{path}: unknown key {key:?}"));
        }
    }
    Ok(())
}

fn expect_bool(value: &serde_json::Value, path: &str) -> Result<bool, String> {
    value
        .as_bool()
        .ok_or_else(|| format!("{path} must be a boolean"))
}

fn expect_u64(value: &serde_json::Value, path: &str) -> Result<u64, String> {
    value
        .as_u64()
        .ok_or_else(|| format!("{path} must be a non-negative integer"))
}

fn expect_string<'a>(value: &'a serde_json::Value, path: &str) -> Result<&'a str, String> {
    value
        .as_str()
        .ok_or_else(|| format!("{path} must be a string"))
}

fn optional_string(value: &serde_json::Value, path: &str) -> Result<Option<String>, String> {
    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(text) => Ok(Some(text.clone())),
        _ => Err(format!("{path} must be a string or null")),
    }
}

fn is_clean_absolute_path(text: &str) -> bool {
    if text.is_empty() || text.len() > MAX_SNAPSHOT_PATH_BYTES_FOR_RESOLVE {
        return false;
    }
    if text.contains('\0') || text.contains('\\') || text.contains("//") {
        return false;
    }
    if text.chars().any(char::is_control) {
        return false;
    }
    if !text.starts_with('/') {
        return false;
    }
    if text == "/" {
        return true;
    }
    if text.ends_with('/') {
        return false;
    }
    for segment in text.split('/').skip(1) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return false;
        }
    }
    let path = Path::new(text);
    matches!(path.components().next(), Some(Component::RootDir))
        && !path.components().any(|component| {
            matches!(
                component,
                Component::CurDir | Component::ParentDir | Component::Prefix(_)
            )
        })
}

fn require_clean_path_value(value: &serde_json::Value, path: &str) -> Result<String, String> {
    let text = expect_string(value, path)?;
    if !is_clean_absolute_path(text) {
        return Err(format!(
            "{path} must be a clean absolute path without traversal or malformed separators"
        ));
    }
    Ok(text.to_string())
}

fn optional_clean_path(value: &serde_json::Value, path: &str) -> Result<Option<String>, String> {
    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(text) => {
            if !is_clean_absolute_path(text) {
                return Err(format!(
                    "{path} must be a clean absolute path without traversal or malformed separators"
                ));
            }
            Ok(Some(text.clone()))
        }
        _ => Err(format!("{path} must be a path string or null")),
    }
}

fn optional_u8(value: &serde_json::Value, path: &str) -> Result<Option<u8>, String> {
    match value {
        serde_json::Value::Null => Ok(None),
        _ => {
            let number = expect_u64(value, path)?;
            let narrowed = u8::try_from(number)
                .map_err(|_| format!("{path} must fit in an unsigned 8-bit integer"))?;
            Ok(Some(narrowed))
        }
    }
}

fn optional_i32(value: &serde_json::Value, path: &str) -> Result<Option<i32>, String> {
    match value {
        serde_json::Value::Null => Ok(None),
        _ => {
            let number = value
                .as_i64()
                .ok_or_else(|| format!("{path} must be a signed integer or null"))?;
            let narrowed = i32::try_from(number)
                .map_err(|_| format!("{path} must fit in a signed 32-bit integer"))?;
            Ok(Some(narrowed))
        }
    }
}

fn expect_u8(value: &serde_json::Value, path: &str) -> Result<u8, String> {
    let number = expect_u64(value, path)?;
    u8::try_from(number).map_err(|_| format!("{path} must fit in an unsigned 8-bit integer"))
}

fn expect_usize(value: &serde_json::Value, path: &str) -> Result<usize, String> {
    let number = expect_u64(value, path)?;
    usize::try_from(number).map_err(|_| format!("{path} must fit in a usize"))
}

fn expect_u16(value: &serde_json::Value, path: &str) -> Result<u16, String> {
    let number = expect_u64(value, path)?;
    u16::try_from(number).map_err(|_| format!("{path} must fit in an unsigned 16-bit integer"))
}

fn expect_u32(value: &serde_json::Value, path: &str) -> Result<u32, String> {
    let number = expect_u64(value, path)?;
    u32::try_from(number).map_err(|_| format!("{path} must fit in an unsigned 32-bit integer"))
}

fn normalize_ip_addr(value: &serde_json::Value, path: &str) -> Result<Option<String>, String> {
    let Some(text) = optional_string(value, path)? else {
        return Ok(None);
    };
    let address = text
        .parse::<std::net::IpAddr>()
        .map_err(|_| format!("{path} must be a valid IP address"))?;
    Ok(Some(address.to_string()))
}

fn normalized_bool(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    default: bool,
) -> bool {
    object
        .get(key)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(default)
}

fn normalized_u64(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    default: u64,
) -> u64 {
    object
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(default)
}

fn expect_allowed_string<'a>(
    value: &'a serde_json::Value,
    path: &str,
    allowed: &[&str],
) -> Result<&'a str, String> {
    let text = expect_string(value, path)?;
    if !allowed.contains(&text) {
        return Err(format!("{path} has an unsupported value {text:?}"));
    }
    Ok(text)
}

fn normalize_mac_string(value: &serde_json::Value, path: &str) -> Result<Option<String>, String> {
    let Some(text) = optional_string(value, path)? else {
        return Ok(None);
    };
    Ok(Some(normalize_mac_text(&text, path)?))
}

fn is_valid_mac_string(text: &str) -> bool {
    let parts: Vec<&str> = text.split(':').collect();
    parts.len() == 6
        && parts
            .iter()
            .all(|part| part.len() == 2 && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn normalize_mac_text(text: &str, path: &str) -> Result<String, String> {
    if !is_valid_mac_string(text) {
        return Err(format!("{path} must be a colon-separated MAC address"));
    }
    Ok(text
        .split(':')
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(":"))
}

fn normalize_host_cpu_list(
    value: &serde_json::Value,
    path: &str,
) -> Result<Vec<serde_json::Value>, String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("{path} must be an array"))?;
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let item_path = format!("{path}[{index}]");
        let cpu = expect_usize(item, &item_path)?;
        let stored = u64::try_from(cpu)
            .map_err(|_| format!("{item_path} must fit in an unsigned 64-bit integer"))?;
        out.push(serde_json::Value::Number(stored.into()));
    }
    Ok(out)
}

fn normalize_cpu_affinity(
    value: &serde_json::Value,
    path: &str,
) -> Result<Option<serde_json::Value>, String> {
    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Array(items) if items.is_empty() => Ok(None),
        serde_json::Value::Array(items) => {
            let mut normalized = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let item_path = format!("{path}[{index}]");
                let object = as_object(item, &item_path)?;
                reject_unknown_keys(object, &["vcpu", "host_cpus"], &item_path)?;
                let vcpu = object
                    .get("vcpu")
                    .ok_or_else(|| format!("{item_path}.vcpu is required"))
                    .and_then(|v| expect_u64(v, &format!("{item_path}.vcpu")))?;
                if vcpu > u32::MAX as u64 {
                    return Err(format!(
                        "{item_path}.vcpu must fit in an unsigned 32-bit integer"
                    ));
                }
                let host_cpus = object
                    .get("host_cpus")
                    .ok_or_else(|| format!("{item_path}.host_cpus is required"))
                    .and_then(|v| normalize_host_cpu_list(v, &format!("{item_path}.host_cpus")))?;
                let mut entry = serde_json::Map::new();
                entry.insert("vcpu".to_string(), serde_json::Value::Number(vcpu.into()));
                entry.insert("host_cpus".to_string(), serde_json::Value::Array(host_cpus));
                normalized.push(serde_json::Value::Object(entry));
            }
            Ok(Some(serde_json::Value::Array(normalized)))
        }
        _ => Err(format!("{path} must be an array or null")),
    }
}

fn normalize_queue_affinity(
    value: &serde_json::Value,
    path: &str,
) -> Result<Option<serde_json::Value>, String> {
    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Array(items) if items.is_empty() => Ok(None),
        serde_json::Value::Array(items) => {
            let mut normalized = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let item_path = format!("{path}[{index}]");
                let object = as_object(item, &item_path)?;
                reject_unknown_keys(object, &["queue_index", "host_cpus"], &item_path)?;
                let queue_index = object
                    .get("queue_index")
                    .ok_or_else(|| format!("{item_path}.queue_index is required"))
                    .and_then(|v| expect_u64(v, &format!("{item_path}.queue_index")))?;
                if queue_index > u16::MAX as u64 {
                    return Err(format!(
                        "{item_path}.queue_index must fit in an unsigned 16-bit integer"
                    ));
                }
                let host_cpus = object
                    .get("host_cpus")
                    .ok_or_else(|| format!("{item_path}.host_cpus is required"))
                    .and_then(|v| normalize_host_cpu_list(v, &format!("{item_path}.host_cpus")))?;
                let mut entry = serde_json::Map::new();
                entry.insert(
                    "queue_index".to_string(),
                    serde_json::Value::Number(queue_index.into()),
                );
                entry.insert("host_cpus".to_string(), serde_json::Value::Array(host_cpus));
                normalized.push(serde_json::Value::Object(entry));
            }
            Ok(Some(serde_json::Value::Array(normalized)))
        }
        _ => Err(format!("{path} must be an array or null")),
    }
}

fn normalize_token_bucket(
    value: &serde_json::Value,
    path: &str,
) -> Result<Option<serde_json::Value>, String> {
    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Object(object) => {
            reject_unknown_keys(object, &["size", "one_time_burst", "refill_time"], path)?;
            let size = object
                .get("size")
                .ok_or_else(|| format!("{path}.size is required"))
                .and_then(|v| expect_u64(v, &format!("{path}.size")))?;
            let refill_time = object
                .get("refill_time")
                .ok_or_else(|| format!("{path}.refill_time is required"))
                .and_then(|v| expect_u64(v, &format!("{path}.refill_time")))?;
            let mut out = serde_json::Map::new();
            out.insert("size".to_string(), serde_json::Value::Number(size.into()));
            if let Some(value) = object.get("one_time_burst") {
                match value {
                    serde_json::Value::Null => {}
                    _ => {
                        let burst = expect_u64(value, &format!("{path}.one_time_burst"))?;
                        out.insert(
                            "one_time_burst".to_string(),
                            serde_json::Value::Number(burst.into()),
                        );
                    }
                }
            }
            out.insert(
                "refill_time".to_string(),
                serde_json::Value::Number(refill_time.into()),
            );
            Ok(Some(serde_json::Value::Object(out)))
        }
        _ => Err(format!("{path} must be an object or null")),
    }
}

pub(crate) fn normalize_rate_limiter_config(
    value: &serde_json::Value,
    path: &str,
) -> Result<Option<serde_json::Value>, String> {
    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Object(object) => {
            reject_unknown_keys(object, &["bandwidth", "ops"], path)?;
            let mut out = serde_json::Map::new();
            for key in ["bandwidth", "ops"] {
                if let Some(value) = object.get(key) {
                    if let Some(bucket) = normalize_token_bucket(value, &format!("{path}.{key}"))? {
                        out.insert(key.to_string(), bucket);
                    }
                }
            }
            // Preserve presence for vhost-user validation: serde parses an
            // empty object as `Some(RateLimiterConfig::default())`, which v53
            // rejects on vhost-user devices even when both buckets are empty.
            Ok(Some(serde_json::Value::Object(out)))
        }
        _ => Err(format!("{path} must be an object or null")),
    }
}

fn insert_bool_with_default(
    out: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    value: &serde_json::Value,
    default: bool,
    path: &str,
) -> Result<(), String> {
    let actual = expect_bool(value, path)?;
    if actual != default {
        out.insert(key.to_string(), serde_json::Value::Bool(actual));
    }
    Ok(())
}

fn insert_usize_with_default(
    out: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    value: &serde_json::Value,
    default: usize,
    path: &str,
) -> Result<(), String> {
    let actual = expect_usize(value, path)?;
    if actual != default {
        let stored = u64::try_from(actual)
            .map_err(|_| format!("{path} must fit in an unsigned 64-bit integer"))?;
        out.insert(key.to_string(), serde_json::Value::Number(stored.into()));
    }
    Ok(())
}

fn insert_u16_with_default(
    out: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    value: &serde_json::Value,
    default: u16,
    path: &str,
) -> Result<(), String> {
    let actual = expect_u16(value, path)?;
    if actual != default {
        out.insert(key.to_string(), serde_json::Value::Number(actual.into()));
    }
    Ok(())
}

fn insert_u8_with_default(
    out: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    value: &serde_json::Value,
    default: u8,
    path: &str,
) -> Result<(), String> {
    let actual = expect_u8(value, path)?;
    if actual != default {
        out.insert(key.to_string(), serde_json::Value::Number(actual.into()));
    }
    Ok(())
}

// Cloud Hypervisor v53 `vmm/src/config.rs` caps vCPUs at 8192 with the KVM
// feature on x86_64 Linux, and at 255 on all other supported targets. Use the
// shared ADR-055 constant so model, payload, and restore bounds cannot drift.
const MAX_SUPPORTED_CPUS: u32 = chv_common::hypervisor::MAX_SUPPORTED_VCPUS;

fn normalize_cpus(value: &serde_json::Value, label: &str) -> Result<serde_json::Value, String> {
    let path = format!("{label}.cpus");
    let object = as_object(value, &path)?;
    reject_unknown_keys(
        object,
        &[
            "boot_vcpus",
            "max_vcpus",
            "topology",
            "kvm_hyperv",
            "max_phys_bits",
            "affinity",
            "features",
            "nested",
            "core_scheduling",
            "profile",
        ],
        &path,
    )?;
    let boot_vcpus = object
        .get("boot_vcpus")
        .ok_or_else(|| format!("{path}.boot_vcpus is required"))
        .and_then(|value| expect_u32(value, &format!("{path}.boot_vcpus")))?;
    let max_vcpus = object
        .get("max_vcpus")
        .ok_or_else(|| format!("{path}.max_vcpus is required"))
        .and_then(|value| expect_u32(value, &format!("{path}.max_vcpus")))?;
    if boot_vcpus == 0 {
        return Err(format!("{path}.boot_vcpus must be greater than zero"));
    }
    if max_vcpus < boot_vcpus {
        return Err(format!(
            "{path}.max_vcpus must be greater than or equal to boot_vcpus"
        ));
    }
    if max_vcpus > MAX_SUPPORTED_CPUS {
        return Err(format!(
            "{path}.max_vcpus must not exceed {MAX_SUPPORTED_CPUS}"
        ));
    }
    let mut out = serde_json::Map::new();
    out.insert(
        "boot_vcpus".to_string(),
        serde_json::Value::Number(boot_vcpus.into()),
    );
    out.insert(
        "max_vcpus".to_string(),
        serde_json::Value::Number(max_vcpus.into()),
    );
    if let Some(topology) = object.get("topology") {
        match topology {
            serde_json::Value::Null => {}
            serde_json::Value::Object(map) => {
                let topology_path = format!("{path}.topology");
                reject_unknown_keys(
                    map,
                    &[
                        "threads_per_core",
                        "cores_per_die",
                        "dies_per_package",
                        "packages",
                    ],
                    &topology_path,
                )?;
                let threads = map
                    .get("threads_per_core")
                    .ok_or_else(|| format!("{topology_path}.threads_per_core is required"))
                    .and_then(|v| expect_u16(v, &format!("{topology_path}.threads_per_core")))?;
                let cores = map
                    .get("cores_per_die")
                    .ok_or_else(|| format!("{topology_path}.cores_per_die is required"))
                    .and_then(|v| expect_u16(v, &format!("{topology_path}.cores_per_die")))?;
                let dies = map
                    .get("dies_per_package")
                    .ok_or_else(|| format!("{topology_path}.dies_per_package is required"))
                    .and_then(|v| expect_u16(v, &format!("{topology_path}.dies_per_package")))?;
                let packages = map
                    .get("packages")
                    .ok_or_else(|| format!("{topology_path}.packages is required"))
                    .and_then(|v| expect_u16(v, &format!("{topology_path}.packages")))?;
                // Cloud Hypervisor v53 `VmConfig::validate` topology checks.
                if threads == 0 || cores == 0 || dies == 0 || packages == 0 {
                    return Err(format!("{topology_path} parts must all be non-zero"));
                }
                #[cfg(target_arch = "x86_64")]
                if threads > 2 {
                    return Err(format!(
                        "{topology_path}.threads_per_core must not exceed 2 on x86_64"
                    ));
                }
                #[cfg(target_arch = "aarch64")]
                if dies != 1 {
                    return Err(format!(
                        "{topology_path}.dies_per_package must be 1 on aarch64"
                    ));
                }
                let total =
                    u64::from(threads) * u64::from(cores) * u64::from(dies) * u64::from(packages);
                if total != u64::from(max_vcpus) {
                    return Err(format!(
                        "{topology_path} must multiply to max_vcpus ({max_vcpus})"
                    ));
                }
                let derived_default = threads == 1
                    && u64::from(cores) == u64::from(max_vcpus)
                    && dies == 1
                    && packages == 1;
                if !derived_default {
                    let mut normalized = serde_json::Map::new();
                    normalized.insert(
                        "threads_per_core".to_string(),
                        serde_json::Value::Number(threads.into()),
                    );
                    normalized.insert(
                        "cores_per_die".to_string(),
                        serde_json::Value::Number(cores.into()),
                    );
                    normalized.insert(
                        "dies_per_package".to_string(),
                        serde_json::Value::Number(dies.into()),
                    );
                    normalized.insert(
                        "packages".to_string(),
                        serde_json::Value::Number(packages.into()),
                    );
                    out.insert(
                        "topology".to_string(),
                        serde_json::Value::Object(normalized),
                    );
                }
            }
            _ => return Err(format!("{path}.topology must be an object or null")),
        }
    }
    if let Some(value) = object.get("kvm_hyperv") {
        insert_bool_with_default(
            &mut out,
            "kvm_hyperv",
            value,
            false,
            &format!("{path}.kvm_hyperv"),
        )?;
    }
    if let Some(value) = object.get("max_phys_bits") {
        insert_u8_with_default(
            &mut out,
            "max_phys_bits",
            value,
            46,
            &format!("{path}.max_phys_bits"),
        )?;
    }
    if let Some(value) = object.get("affinity") {
        if let Some(affinity) = normalize_cpu_affinity(value, &format!("{path}.affinity"))? {
            out.insert("affinity".to_string(), affinity);
        }
    }
    if let Some(value) = object.get("features") {
        match value {
            serde_json::Value::Null => {}
            serde_json::Value::Object(features) => {
                let features_path = format!("{path}.features");
                reject_unknown_keys(features, &["amx"], &features_path)?;
                if let Some(amx_value) = features.get("amx") {
                    if expect_bool(amx_value, &format!("{features_path}.amx"))? {
                        let mut normalized = serde_json::Map::new();
                        normalized.insert("amx".to_string(), serde_json::Value::Bool(true));
                        out.insert(
                            "features".to_string(),
                            serde_json::Value::Object(normalized),
                        );
                    }
                }
            }
            _ => return Err(format!("{path}.features must be an object or null")),
        }
    }
    if let Some(value) = object.get("nested") {
        insert_bool_with_default(&mut out, "nested", value, true, &format!("{path}.nested"))?;
    }
    if let Some(value) = object.get("core_scheduling") {
        let scheduling = expect_allowed_string(
            value,
            &format!("{path}.core_scheduling"),
            &["Vm", "Vcpu", "Off"],
        )?;
        if scheduling != "Vm" {
            out.insert(
                "core_scheduling".to_string(),
                serde_json::Value::String(scheduling.to_string()),
            );
        }
    }
    if let Some(value) = object.get("profile") {
        let profile = expect_allowed_string(value, &format!("{path}.profile"), &["Host"])?;
        if profile != "Host" {
            out.insert(
                "profile".to_string(),
                serde_json::Value::String(profile.to_string()),
            );
        }
    }
    Ok(serde_json::Value::Object(out))
}

fn normalize_memory(value: &serde_json::Value, label: &str) -> Result<serde_json::Value, String> {
    let path = format!("{label}.memory");
    let object = as_object(value, &path)?;
    reject_unknown_keys(
        object,
        &[
            "size",
            "mergeable",
            "hotplug_method",
            "hotplug_size",
            "hotplugged_size",
            "shared",
            "hugepages",
            "hugepage_size",
            "prefault",
            "reserve",
            "thp",
        ],
        &path,
    )?;
    let size = object
        .get("size")
        .ok_or_else(|| format!("{path}.size is required"))
        .and_then(|value| expect_u64(value, &format!("{path}.size")))?;
    if size == 0 {
        return Err(format!("{path}.size must be greater than zero"));
    }
    let mut out = serde_json::Map::new();
    out.insert("size".to_string(), serde_json::Value::Number(size.into()));
    for (key, default) in [
        ("mergeable", false),
        ("shared", false),
        ("hugepages", false),
        ("prefault", false),
        ("reserve", false),
        ("thp", true),
    ] {
        if let Some(value) = object.get(key) {
            insert_bool_with_default(&mut out, key, value, default, &format!("{path}.{key}"))?;
        }
    }
    // #1204 B4.1 strict create-time reservation normalization. Unreserved
    // configs carry no hotplug keys; Cloud Hypervisor's legacy/default memory
    // serialization also emits `hotplug_method: "Acpi"` without `hotplug_size`,
    // which normalizes to the same unreserved shape by omitting both keys.
    // A reserved ACPI config carries an explicit "Acpi" method and positive
    // checked `hotplug_size` whose sum is the reserved ceiling. `VirtioMem`,
    // `hotplugged_size`, explicit zero sizes, and partial/unknown shapes fail
    // closed.
    let hotplug_method = match object.get("hotplug_method") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => {
            let method = expect_string(value, &format!("{path}.hotplug_method"))?;
            match method {
                "Acpi" => Some("Acpi"),
                "VirtioMem" => {
                    return Err(format!(
                        "{path}.hotplug_method VirtioMem is recognized but unsupported in B4.1 ({}); refusing restore",
                        cellhv_core_types::COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED
                    ))
                }
                _ => {
                    return Err(format!(
                        "{path}.hotplug_method has an unsupported value"
                    ))
                }
            }
        }
    };
    let hotplug_size = match object.get("hotplug_size") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(expect_u64(value, &format!("{path}.hotplug_size"))?),
    };
    if object
        .get("hotplugged_size")
        .is_some_and(|value| !value.is_null())
    {
        return Err(format!(
            "{path}.hotplugged_size is not valid for B4.1 create-time ACPI reservation carriage"
        ));
    }
    match (hotplug_method, hotplug_size) {
        (None, None) | (Some("Acpi"), None) => {
            // Unreserved, including CH's default ACPI method key without a
            // hotplug size; omit both keys from normalized output.
        }
        (Some("Acpi"), Some(hotplug_size)) if hotplug_size > 0 => {
            size.checked_add(hotplug_size)
                .filter(|max| *max <= cellhv_core_types::MAX_SUPPORTED_MEMORY_BYTES)
                .ok_or_else(|| {
                    format!(
                        "{path} ACPI reservation ceiling overflows or exceeds the reviewed 1 TiB ceiling"
                    )
                })?;
            out.insert(
                "hotplug_method".to_string(),
                serde_json::Value::String("Acpi".to_string()),
            );
            out.insert(
                "hotplug_size".to_string(),
                serde_json::Value::Number(hotplug_size.into()),
            );
        }
        (Some("Acpi"), _) => {
            return Err(format!(
                "{path}.hotplug_method Acpi requires positive {path}.hotplug_size"
            ))
        }
        (None, Some(_)) => {
            return Err(format!(
                "{path}.hotplug_size requires explicit {path}.hotplug_method Acpi"
            ))
        }
        _ => {
            return Err(format!(
                "{path} carries incoherent memory hotplug reservation keys"
            ))
        }
    }
    if let Some(value) = object.get("hugepage_size") {
        match value {
            serde_json::Value::Null => {}
            _ => {
                let number = expect_u64(value, &format!("{path}.hugepage_size"))?;
                out.insert(
                    "hugepage_size".to_string(),
                    serde_json::Value::Number(number.into()),
                );
            }
        }
    }
    // Cloud Hypervisor v53 `VmConfig::validate` memory cross-field checks.
    if let Some(hugepage_size) = out.get("hugepage_size").and_then(serde_json::Value::as_u64) {
        if !normalized_bool(&out, "hugepages", false) {
            return Err(format!(
                "{path}.hugepage_size requires {path}.hugepages to be true"
            ));
        }
        if !hugepage_size.is_power_of_two() {
            return Err(format!("{path}.hugepage_size must be a power of two"));
        }
        if let Err(reason) = chv_common::hypervisor::validate_hugepage_size_bytes(hugepage_size) {
            return Err(format!("{path}.hugepage_size {reason}"));
        }
        if size == 0 || size % hugepage_size != 0 {
            return Err(format!(
                "{path}.hugepage_size must exactly divide positive {path}.size ({size})"
            ));
        }
    }
    if normalized_bool(&out, "shared", false) && normalized_bool(&out, "mergeable", false) {
        return Err(format!(
            "{path}.shared and {path}.mergeable must not both be true"
        ));
    }
    Ok(serde_json::Value::Object(out))
}

fn normalize_payload(
    value: &serde_json::Value,
    label: &str,
) -> Result<Option<serde_json::Value>, String> {
    let path = format!("{label}.payload");
    if value.is_null() {
        return Ok(None);
    }
    let object = as_object(value, &path)?;
    reject_unknown_keys(
        object,
        &["kernel", "firmware", "cmdline", "initramfs"],
        &path,
    )?;
    let mut out = serde_json::Map::new();
    for key in ["kernel", "firmware", "initramfs"] {
        if let Some(value) = object.get(key) {
            match value {
                serde_json::Value::Null => {}
                _ => {
                    let path_value = require_clean_path_value(value, &format!("{path}.{key}"))?;
                    out.insert(key.to_string(), serde_json::Value::String(path_value));
                }
            }
        }
    }
    if let Some(value) = object.get("cmdline") {
        match value {
            serde_json::Value::Null => {}
            serde_json::Value::String(cmdline) => {
                out.insert(
                    "cmdline".to_string(),
                    serde_json::Value::String(cmdline.clone()),
                );
            }
            _ => return Err(format!("{path}.cmdline must be a string or null")),
        }
    }
    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(serde_json::Value::Object(out)))
    }
}

fn normalize_disks(
    value: &serde_json::Value,
    label: &str,
) -> Result<Vec<serde_json::Value>, String> {
    let path = format!("{label}.disks");
    match value {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, item)| normalize_disk(item, &format!("{path}[{index}]")))
            .collect(),
        _ => Err(format!("{path} must be an array or null")),
    }
}

fn normalize_disk(value: &serde_json::Value, path: &str) -> Result<serde_json::Value, String> {
    let object = as_object(value, path)?;
    let mut out = serde_json::Map::new();
    for (key, value) in object {
        let field_path = format!("{path}.{key}");
        match key.as_str() {
            "path" => {
                if let Some(path_value) = optional_clean_path(value, &field_path)? {
                    out.insert("path".to_string(), serde_json::Value::String(path_value));
                }
            }
            "id" | "serial" | "rate_limit_group" => {
                if let Some(text) = optional_string(value, &field_path)? {
                    out.insert(key.clone(), serde_json::Value::String(text));
                }
            }
            "pci_device_id" => {
                if let Some(value) = optional_u8(value, &field_path)? {
                    out.insert(key.clone(), serde_json::Value::Number(value.into()));
                }
            }
            "vhost_socket" => {
                if let Some(text) = optional_clean_path(value, &field_path)? {
                    out.insert(key.clone(), serde_json::Value::String(text));
                }
            }
            "readonly" => insert_bool_with_default(&mut out, key, value, false, &field_path)?,
            "direct" => insert_bool_with_default(&mut out, key, value, false, &field_path)?,
            "vhost_user" => insert_bool_with_default(&mut out, key, value, false, &field_path)?,
            "disable_io_uring" => {
                insert_bool_with_default(&mut out, key, value, false, &field_path)?
            }
            "disable_aio" => insert_bool_with_default(&mut out, key, value, false, &field_path)?,
            "backing_files" => insert_bool_with_default(&mut out, key, value, false, &field_path)?,
            "sparse" => insert_bool_with_default(&mut out, key, value, true, &field_path)?,
            "iommu" => insert_bool_with_default(&mut out, key, value, false, &field_path)?,
            "num_queues" => insert_usize_with_default(&mut out, key, value, 1, &field_path)?,
            "queue_size" => insert_u16_with_default(&mut out, key, value, 128, &field_path)?,
            "pci_segment" => insert_u16_with_default(&mut out, key, value, 0, &field_path)?,
            "image_type" => {
                let image_type = expect_allowed_string(
                    value,
                    &field_path,
                    &["Raw", "Qcow2", "FixedVhd", "Vhdx", "Unknown"],
                )?;
                if image_type != "Unknown" {
                    out.insert(
                        key.clone(),
                        serde_json::Value::String(image_type.to_string()),
                    );
                }
            }
            "lock_granularity" => {
                let granularity =
                    expect_allowed_string(value, &field_path, &["ByteRange", "Full"])?;
                if granularity != "ByteRange" {
                    out.insert(
                        key.clone(),
                        serde_json::Value::String(granularity.to_string()),
                    );
                }
            }
            "queue_affinity" => {
                if let Some(affinity) = normalize_queue_affinity(value, &field_path)? {
                    out.insert(key.clone(), affinity);
                }
            }
            "rate_limiter_config" => {
                if let Some(config) = normalize_rate_limiter_config(value, &field_path)? {
                    out.insert(key.clone(), config);
                }
            }
            _ => return Err(format!("{path}: unknown key {key:?}")),
        }
    }
    Ok(serde_json::Value::Object(out))
}

fn normalize_net(value: &serde_json::Value, label: &str) -> Result<Vec<serde_json::Value>, String> {
    let path = format!("{label}.net");
    match value {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, item)| normalize_net_nic(item, &format!("{path}[{index}]")))
            .collect(),
        _ => Err(format!("{path} must be an array or null")),
    }
}

fn normalize_net_nic(value: &serde_json::Value, path: &str) -> Result<serde_json::Value, String> {
    let object = as_object(value, path)?;
    let mut out = serde_json::Map::new();
    for (key, value) in object {
        let field_path = format!("{path}.{key}");
        match key.as_str() {
            "fds" => {
                // Cloud Hypervisor v53 does not serialize net fds and its
                // deserializer turns any non-null value into invalid `-1`
                // descriptors, so no non-null fds are valid for restore.
                if !value.is_null() {
                    return Err(format!("{field_path} is unsupported"));
                }
            }
            "id" | "tap" => {
                if let Some(text) = optional_string(value, &field_path)? {
                    out.insert(key.clone(), serde_json::Value::String(text));
                }
            }
            "ip" | "mask" => {
                if let Some(text) = normalize_ip_addr(value, &field_path)? {
                    out.insert(key.clone(), serde_json::Value::String(text));
                }
            }
            "mac" | "host_mac" => {
                if let Some(text) = normalize_mac_string(value, &field_path)? {
                    out.insert(key.clone(), serde_json::Value::String(text));
                }
            }
            "pci_device_id" => {
                if let Some(value) = optional_u8(value, &field_path)? {
                    out.insert(key.clone(), serde_json::Value::Number(value.into()));
                }
            }
            "vhost_socket" => {
                if let Some(text) = optional_clean_path(value, &field_path)? {
                    out.insert(key.clone(), serde_json::Value::String(text));
                }
            }
            "mtu" => match value {
                serde_json::Value::Null => {}
                _ => {
                    let mtu = expect_u16(value, &field_path)?;
                    let mtu = u64::from(mtu);
                    if !(MIN_NET_MTU..=MAX_NET_MTU).contains(&mtu) {
                        return Err(format!(
                            "{field_path} must be within {MIN_NET_MTU}-{MAX_NET_MTU}"
                        ));
                    }
                    // Cloud Hypervisor's default net MTU is 1500; canonicalize
                    // an explicit default to omission so absent and explicit
                    // 1500 compare equal while non-default mismatches refuse.
                    if mtu != DEFAULT_NET_MTU {
                        out.insert(key.clone(), serde_json::Value::Number(mtu.into()));
                    }
                }
            },
            "num_queues" => insert_usize_with_default(&mut out, key, value, 2, &field_path)?,
            "queue_size" => insert_u16_with_default(&mut out, key, value, 256, &field_path)?,
            "pci_segment" => insert_u16_with_default(&mut out, key, value, 0, &field_path)?,
            "vhost_user" => insert_bool_with_default(&mut out, key, value, false, &field_path)?,
            "iommu" => insert_bool_with_default(&mut out, key, value, false, &field_path)?,
            "offload_tso" => insert_bool_with_default(&mut out, key, value, true, &field_path)?,
            "offload_ufo" => insert_bool_with_default(&mut out, key, value, true, &field_path)?,
            "offload_csum" => insert_bool_with_default(&mut out, key, value, true, &field_path)?,
            "vhost_mode" => {
                let mode = expect_allowed_string(value, &field_path, &["Client", "Server"])?;
                if mode != "Client" {
                    out.insert(key.clone(), serde_json::Value::String(mode.to_string()));
                }
            }
            "rate_limiter_config" => {
                if let Some(config) = normalize_rate_limiter_config(value, &field_path)? {
                    out.insert(key.clone(), config);
                }
            }
            _ => return Err(format!("{path}: unknown key {key:?}")),
        }
    }
    Ok(serde_json::Value::Object(out))
}

fn normalize_console(
    name: &str,
    value: &serde_json::Value,
    label: &str,
) -> Result<Option<serde_json::Value>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let path = format!("{label}.{name}");
    let object = as_object(value, &path)?;
    // Cloud Hypervisor v53 `SerialConfig` flattens only CommonConsoleConfig
    // (`mode`, `file`, `socket`); it is not a PCI device. `ConsoleConfig`
    // additionally flattens PciDeviceCommonConfig (`id`, `iommu`,
    // `pci_segment`, `pci_device_id`).
    let serial = name == "serial";
    let allowed: &[&str] = if serial {
        &["mode", "file", "socket"]
    } else {
        &[
            "mode",
            "file",
            "socket",
            "iommu",
            "pci_segment",
            "pci_device_id",
            "id",
        ]
    };
    reject_unknown_keys(object, allowed, &path)?;
    let mode = object
        .get("mode")
        .ok_or_else(|| format!("{path}.mode is required"))
        .and_then(|value| expect_string(value, &format!("{path}.mode")))?;
    if !matches!(mode, "Off" | "Pty" | "File" | "Socket" | "Tty" | "Null") {
        return Err(format!("{path}.mode has an unsupported value"));
    }
    let file = match object.get("file") {
        Some(value) => optional_clean_path(value, &format!("{path}.file"))?,
        None => None,
    };
    let socket = match object.get("socket") {
        Some(value) => optional_clean_path(value, &format!("{path}.socket"))?,
        None => None,
    };
    match mode {
        "Socket" => {
            if socket.is_none() {
                return Err(format!("{path}.socket is required for Socket mode"));
            }
        }
        "File" if file.is_none() => {
            return Err(format!("{path}.file is required for File mode"));
        }
        "File" => {}
        _ => {}
    }
    let mut out = serde_json::Map::new();
    out.insert(
        "mode".to_string(),
        serde_json::Value::String(mode.to_string()),
    );
    if let Some(file) = file {
        out.insert("file".to_string(), serde_json::Value::String(file));
    }
    if let Some(socket) = socket {
        out.insert("socket".to_string(), serde_json::Value::String(socket));
    }
    if serial {
        return Ok(Some(serde_json::Value::Object(out)));
    }
    if let Some(value) = object.get("iommu") {
        insert_bool_with_default(&mut out, "iommu", value, false, &format!("{path}.iommu"))?;
    }
    if let Some(value) = object.get("pci_segment") {
        insert_u16_with_default(
            &mut out,
            "pci_segment",
            value,
            0,
            &format!("{path}.pci_segment"),
        )?;
    }
    if let Some(value) = object.get("pci_device_id") {
        if let Some(number) = optional_u8(value, &format!("{path}.pci_device_id"))? {
            out.insert(
                "pci_device_id".to_string(),
                serde_json::Value::Number(number.into()),
            );
        }
    }
    if let Some(value) = object.get("id") {
        if let Some(text) = optional_string(value, &format!("{path}.id"))? {
            out.insert("id".to_string(), serde_json::Value::String(text));
        }
    }
    Ok(Some(serde_json::Value::Object(out)))
}

fn normalize_vsock(
    value: &serde_json::Value,
    label: &str,
) -> Result<Option<serde_json::Value>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let path = format!("{label}.vsock");
    let object = as_object(value, &path)?;
    reject_unknown_keys(
        object,
        &[
            "cid",
            "socket",
            "iommu",
            "pci_segment",
            "pci_device_id",
            "id",
        ],
        &path,
    )?;
    let cid = object
        .get("cid")
        .ok_or_else(|| format!("{path}.cid is required"))
        .and_then(|value| expect_u32(value, &format!("{path}.cid")))?;
    // Cloud Hypervisor v53 `VmConfig::validate` rejects the reserved CIDs
    // `u32::MAX`, 0, 1, and 2.
    if matches!(cid, u32::MAX | 0 | 1 | 2) {
        return Err(format!("{path}.cid uses a reserved vsock context id"));
    }
    let socket = object
        .get("socket")
        .ok_or_else(|| format!("{path}.socket is required"))
        .and_then(|value| require_clean_path_value(value, &format!("{path}.socket")))?;
    let mut out = serde_json::Map::new();
    out.insert("cid".to_string(), serde_json::Value::Number(cid.into()));
    out.insert("socket".to_string(), serde_json::Value::String(socket));
    if let Some(value) = object.get("iommu") {
        insert_bool_with_default(&mut out, "iommu", value, false, &format!("{path}.iommu"))?;
    }
    if let Some(value) = object.get("pci_segment") {
        insert_u16_with_default(
            &mut out,
            "pci_segment",
            value,
            0,
            &format!("{path}.pci_segment"),
        )?;
    }
    if let Some(value) = object.get("pci_device_id") {
        if let Some(number) = optional_u8(value, &format!("{path}.pci_device_id"))? {
            out.insert(
                "pci_device_id".to_string(),
                serde_json::Value::Number(number.into()),
            );
        }
    }
    if let Some(value) = object.get("id") {
        if let Some(text) = optional_string(value, &format!("{path}.id"))? {
            out.insert("id".to_string(), serde_json::Value::String(text));
        }
    }
    Ok(Some(serde_json::Value::Object(out)))
}

/// Strictly normalize the optional virtio-balloon object emitted by the
/// runtime create payload or a Cloud Hypervisor v53 snapshot. Absent/null
/// means no device; a configured balloon must carry `size`, `deflate_on_oom`,
/// and `free_page_reporting` plus optional flattened `PciDeviceCommonConfig`
/// fields (`id`, `iommu`, `pci_segment`, `pci_device_id`) with no unknown
/// keys. PCI defaults are stripped so a v53 snapshot with `pci_segment: 0`
/// matches the canonical three-key persisted CHV payload; non-default PCI
/// fields are retained so mismatch/out-of-range validation fails closed.
fn normalize_balloon(
    value: &serde_json::Value,
    label: &str,
) -> Result<Option<serde_json::Value>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let path = format!("{label}.balloon");
    let object = as_object(value, &path)?;
    reject_unknown_keys(
        object,
        &[
            "size",
            "deflate_on_oom",
            "free_page_reporting",
            "id",
            "iommu",
            "pci_segment",
            "pci_device_id",
        ],
        &path,
    )?;
    let size = object
        .get("size")
        .ok_or_else(|| format!("{path}.size is required"))
        .and_then(|value| expect_u64(value, &format!("{path}.size")))?;
    if size > i64::MAX as u64 {
        return Err(format!(
            "{path}.size ({size}) exceeds the signed 64-bit integer bound"
        ));
    }
    let deflate_on_oom = object
        .get("deflate_on_oom")
        .ok_or_else(|| format!("{path}.deflate_on_oom is required"))
        .and_then(|value| expect_bool(value, &format!("{path}.deflate_on_oom")))?;
    let free_page_reporting = object
        .get("free_page_reporting")
        .ok_or_else(|| format!("{path}.free_page_reporting is required"))
        .and_then(|value| expect_bool(value, &format!("{path}.free_page_reporting")))?;
    let mut out = serde_json::Map::new();
    out.insert("size".to_string(), serde_json::Value::Number(size.into()));
    out.insert(
        "deflate_on_oom".to_string(),
        serde_json::Value::Bool(deflate_on_oom),
    );
    out.insert(
        "free_page_reporting".to_string(),
        serde_json::Value::Bool(free_page_reporting),
    );
    if let Some(value) = object.get("iommu") {
        insert_bool_with_default(&mut out, "iommu", value, false, &format!("{path}.iommu"))?;
    }
    if let Some(value) = object.get("pci_segment") {
        insert_u16_with_default(
            &mut out,
            "pci_segment",
            value,
            0,
            &format!("{path}.pci_segment"),
        )?;
    }
    if let Some(value) = object.get("pci_device_id") {
        if let Some(number) = optional_u8(value, &format!("{path}.pci_device_id"))? {
            out.insert(
                "pci_device_id".to_string(),
                serde_json::Value::Number(number.into()),
            );
        }
    }
    if let Some(value) = object.get("id") {
        if let Some(text) = optional_string(value, &format!("{path}.id"))? {
            out.insert("id".to_string(), serde_json::Value::String(text));
        }
    }
    Ok(Some(serde_json::Value::Object(out)))
}

/// Validate that a persisted authorized `vm-config.json` balloon object
/// exactly matches the expected optional VM balloon configuration.
///
/// Absent/null on both sides is valid and preserves historical balloon-less
/// VMs. A configured VM must carry the canonical Cloud Hypervisor balloon
/// object (after strict normalization) with the same size and feature flags;
/// missing, extra, malformed, out-of-bounds, or differing values fail closed.
pub fn validate_persisted_balloon_matches_config(
    persisted_config: &serde_json::Value,
    expected: Option<&chv_common::balloon::BalloonConfig>,
) -> Result<(), String> {
    if !persisted_config.is_object() {
        return Err("persisted vm config must be a JSON object".to_string());
    }
    let null = serde_json::Value::Null;
    let persisted = normalize_balloon(
        persisted_config.get("balloon").unwrap_or(&null),
        "persisted vm config",
    )?;
    if let Some(balloon) = persisted.as_ref() {
        let memory_size = persisted_config
            .get("memory")
            .and_then(|memory| memory.get("size"))
            .and_then(serde_json::Value::as_u64);
        let Some(memory_size) = memory_size else {
            return Err(
                "persisted vm config memory.size is required to validate balloon bounds"
                    .to_string(),
            );
        };
        let size = balloon
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| "persisted vm config balloon.size is required".to_string())?;
        if memory_size == 0 || size >= memory_size {
            return Err(format!(
                "persisted vm config balloon.size ({size}) must be strictly less than memory.size ({memory_size})"
            ));
        }
    }
    match (persisted, expected) {
        (None, None) => Ok(()),
        (Some(persisted), Some(expected)) => {
            let expected = expected.to_ch_json()?;
            if persisted != expected {
                return Err(format!(
                    "persisted vm config balloon does not match the VM definition: persisted={persisted} expected={expected}"
                ));
            }
            Ok(())
        }
        (None, Some(expected)) => Err(format!(
            "persisted vm config has no balloon device but the VM definition requires {expected:?}"
        )),
        (Some(persisted), None) => Err(format!(
            "persisted vm config has a balloon device ({persisted}) but the VM definition has none"
        )),
    }
}

/// Prove the source's persisted authorized `vm-config.json` memory hugepage
/// policy (boolean + optional explicit singular size) matches the live Core
/// definition. Explicit vs absent and size divergence fail closed.
pub fn validate_persisted_hugepage_policy_matches_config(
    persisted_config: &serde_json::Value,
    memory_hugepages: Option<bool>,
    memory_hugepage_size_bytes: Option<u64>,
) -> Result<(), String> {
    let Some(root) = persisted_config.as_object() else {
        return Err("persisted vm config must be a JSON object".to_string());
    };
    let memory = match root.get("memory") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::Object(memory)) => Some(memory),
        Some(_) => {
            return Err("persisted vm config memory must be an object".to_string());
        }
    };
    let Some(memory) = memory else {
        let desired_hugepages = memory_hugepages.unwrap_or(false);
        if desired_hugepages || memory_hugepage_size_bytes.is_some() {
            return Err(format!(
                "persisted vm config has no memory object, but desired hugepage policy is hugepages={desired_hugepages}, hugepage_size={memory_hugepage_size_bytes:?}"
            ));
        }
        return Ok(());
    };
    let persisted_hugepages = match memory.get("hugepages") {
        None | Some(serde_json::Value::Null) => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| "persisted memory.hugepages must be a boolean".to_string())?,
    };
    let persisted_size = match memory.get("hugepage_size") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(value.as_u64().ok_or_else(|| {
            "persisted memory.hugepage_size must be an unsigned integer".to_string()
        })?),
    };
    let desired_hugepages = memory_hugepages.unwrap_or(false);
    if persisted_hugepages != desired_hugepages || persisted_size != memory_hugepage_size_bytes {
        return Err(format!(
            "persisted hugepage policy (hugepages={persisted_hugepages}, hugepage_size={persisted_size:?}) does not match desired policy (hugepages={desired_hugepages}, hugepage_size={memory_hugepage_size_bytes:?})"
        ));
    }
    Ok(())
}

fn normalize_tpm(
    value: &serde_json::Value,
    source: ConfigSource,
    label: &str,
) -> Result<Option<serde_json::Value>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let path = format!("{label}.tpm");
    let object = as_object(value, &path)?;
    let mut out = serde_json::Map::new();
    for (key, value) in object {
        let field_path = format!("{path}.{key}");
        match key.as_str() {
            "socket" => {
                let socket = require_clean_path_value(value, &field_path)?;
                out.insert("socket".to_string(), serde_json::Value::String(socket));
            }
            "type" if source == ConfigSource::Persisted => {
                if !value.is_string() {
                    return Err(format!("{field_path} must be a string"));
                }
                // Legacy persisted `type` is inert and dropped for comparison.
            }
            _ => return Err(format!("{path}: unknown key {key:?}")),
        }
    }
    if !out.contains_key("socket") {
        return Err(format!("{path}.socket is required"));
    }
    Ok(Some(serde_json::Value::Object(out)))
}

fn normalize_rng(
    value: &serde_json::Value,
    label: &str,
) -> Result<Option<serde_json::Value>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let path = format!("{label}.rng");
    let object = as_object(value, &path)?;
    reject_unknown_keys(
        object,
        &["src", "iommu", "pci_segment", "pci_device_id", "id"],
        &path,
    )?;
    let src = match object.get("src") {
        None => return Err(format!("{path}.src is required")),
        Some(serde_json::Value::Null) => return Err(format!("{path}.src must be a path string")),
        Some(value) => require_clean_path_value(value, &format!("{path}.src"))?,
    };
    let mut pci = serde_json::Map::new();
    if let Some(value) = object.get("iommu") {
        insert_bool_with_default(&mut pci, "iommu", value, false, &format!("{path}.iommu"))?;
    }
    if let Some(value) = object.get("pci_segment") {
        insert_u16_with_default(
            &mut pci,
            "pci_segment",
            value,
            0,
            &format!("{path}.pci_segment"),
        )?;
    }
    if let Some(value) = object.get("pci_device_id") {
        if let Some(number) = optional_u8(value, &format!("{path}.pci_device_id"))? {
            pci.insert(
                "pci_device_id".to_string(),
                serde_json::Value::Number(number.into()),
            );
        }
    }
    if let Some(value) = object.get("id") {
        if let Some(text) = optional_string(value, &format!("{path}.id"))? {
            pci.insert("id".to_string(), serde_json::Value::String(text));
        }
    }
    if src == "/dev/urandom" && pci.is_empty() {
        return Ok(None);
    }
    let mut out = serde_json::Map::new();
    out.insert("src".to_string(), serde_json::Value::String(src));
    for (key, value) in pci {
        out.insert(key, value);
    }
    Ok(Some(serde_json::Value::Object(out)))
}

fn normalize_platform(
    value: &serde_json::Value,
    source: ConfigSource,
    label: &str,
) -> Result<Option<serde_json::Value>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let path = format!("{label}.platform");
    let object = as_object(value, &path)?;
    let mut out = serde_json::Map::new();
    let mut seen: BTreeSet<&'static str> = BTreeSet::new();
    for (key, value) in object {
        let field_path = format!("{path}.{key}");
        let canonical = match key.as_str() {
            "num_pci_segments" => "num_pci_segments",
            "iommu_segments" => "iommu_segments",
            "iommu_address_width_bits" => "iommu_address_width_bits",
            "system_serial_number" | "serial_number" => "system_serial_number",
            "system_uuid" | "uuid" => "system_uuid",
            "oem_strings" | "smbios_oem_strings" => "oem_strings",
            "system_manufacturer" => "system_manufacturer",
            "system_product_name" => "system_product_name",
            "system_version" => "system_version",
            "system_family" => "system_family",
            "system_sku_number" => "system_sku_number",
            "chassis_asset_tag" => "chassis_asset_tag",
            "tdx" => "tdx",
            "sev_snp" => "sev_snp",
            "iommufd" => "iommufd",
            "iommufd_fd" => "iommufd_fd",
            "vfio_p2p_dma" => "vfio_p2p_dma",
            "kvm_hyperv" if source == ConfigSource::Persisted => "kvm_hyperv",
            _ => return Err(format!("{path}: unknown key {key:?}")),
        };
        if !seen.insert(canonical) {
            return Err(format!(
                "{path} must not specify multiple aliases for {canonical}"
            ));
        }
        match canonical {
            "num_pci_segments" => {
                let segments = expect_u16(value, &field_path)?;
                if segments == 0 || segments > 96 {
                    return Err(format!(
                        "{field_path} must be between 1 and 96 PCI segments"
                    ));
                }
                if segments != 1 {
                    out.insert(
                        canonical.to_string(),
                        serde_json::Value::Number(segments.into()),
                    );
                }
            }
            "iommu_segments" => match value {
                serde_json::Value::Null => {}
                serde_json::Value::Array(items) => {
                    if !items.is_empty() {
                        let mut normalized = Vec::with_capacity(items.len());
                        for (index, item) in items.iter().enumerate() {
                            let segment = expect_u16(item, &format!("{field_path}[{index}]"))?;
                            normalized.push(serde_json::Value::Number(segment.into()));
                        }
                        out.insert(canonical.to_string(), serde_json::Value::Array(normalized));
                    }
                }
                _ => return Err(format!("{field_path} must be an array or null")),
            },
            "iommu_address_width_bits" => {
                let bits = expect_u8(value, &field_path)?;
                if bits > 64 {
                    return Err(format!(
                        "{field_path} must not exceed 64 address width bits"
                    ));
                }
                if bits != 64 {
                    out.insert(
                        canonical.to_string(),
                        serde_json::Value::Number(bits.into()),
                    );
                }
            }
            "system_serial_number"
            | "system_uuid"
            | "system_manufacturer"
            | "system_product_name"
            | "system_version"
            | "system_family"
            | "system_sku_number"
            | "chassis_asset_tag" => match value {
                serde_json::Value::Null => {}
                serde_json::Value::String(text) => {
                    out.insert(
                        canonical.to_string(),
                        serde_json::Value::String(text.clone()),
                    );
                }
                _ => return Err(format!("{field_path} must be a string or null")),
            },
            "oem_strings" => match value {
                serde_json::Value::Null => {}
                serde_json::Value::Array(items) => {
                    if !items.is_empty() {
                        let mut normalized = Vec::with_capacity(items.len());
                        for (index, item) in items.iter().enumerate() {
                            let text = expect_string(item, &format!("{field_path}[{index}]"))?;
                            normalized.push(serde_json::Value::String(text.to_string()));
                        }
                        out.insert(canonical.to_string(), serde_json::Value::Array(normalized));
                    }
                }
                _ => return Err(format!("{field_path} must be an array or null")),
            },
            "tdx" | "sev_snp" | "iommufd" => {
                insert_bool_with_default(&mut out, canonical, value, false, &field_path)?
            }
            "vfio_p2p_dma" => {
                insert_bool_with_default(&mut out, canonical, value, true, &field_path)?
            }
            "iommufd_fd" => {
                if let Some(fd) = optional_i32(value, &field_path)? {
                    out.insert(canonical.to_string(), serde_json::Value::Number(fd.into()));
                }
            }
            "kvm_hyperv" => {
                let _ = expect_bool(value, &field_path)?;
                // Legacy persisted platform.kvm_hyperv is dropped for comparison.
            }
            _ => unreachable!("platform canonical key is exhaustive"),
        }
    }
    // Cloud Hypervisor v53 `PlatformConfig::validate` cross-field checks.
    let num_pci_segments = out
        .get("num_pci_segments")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(1);
    if let Some(serde_json::Value::Array(items)) = out.get("iommu_segments") {
        for (index, item) in items.iter().enumerate() {
            let segment = item.as_u64().unwrap_or(u64::MAX);
            if segment >= num_pci_segments {
                return Err(format!(
                    "{path}.iommu_segments[{index}] must be less than {path}.num_pci_segments ({num_pci_segments})"
                ));
            }
        }
    }
    if out.contains_key("iommufd_fd") && !normalized_bool(&out, "iommufd", false) {
        return Err(format!(
            "{path}.iommufd_fd requires {path}.iommufd to be true"
        ));
    }
    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(serde_json::Value::Object(out)))
    }
}

fn validate_debug_console(value: &serde_json::Value, label: &str) -> Result<(), String> {
    if value.is_null() {
        return Ok(());
    }
    let path = format!("{label}.debug_console");
    let object = as_object(value, &path)?;
    reject_unknown_keys(object, &["file", "mode", "iobase"], &path)?;
    if let Some(file) = object.get("file") {
        match file {
            serde_json::Value::Null => {}
            _ => return Err(format!("{path}.file must be absent or null for restore")),
        }
    }
    let mode = object
        .get("mode")
        .ok_or_else(|| format!("{path}.mode is required"))
        .and_then(|mode| expect_string(mode, &format!("{path}.mode")))?;
    if mode != "Off" {
        return Err(format!("{path}.mode must be \"Off\" for restore"));
    }
    // Cloud Hypervisor v53 `DebugConsoleConfig::default()` sets `iobase` to
    // `Some(devices::debug_console::DEFAULT_PORT as u16)` where
    // DEFAULT_PORT = 0xe9 (233). `None`/absent also resolves to 233 in
    // device_manager. Any other explicit port (notably the old 1016 value) is
    // rejected for restore.
    if let Some(iobase) = object.get("iobase") {
        match iobase {
            serde_json::Value::Null => {}
            _ => {
                let iobase = expect_u16(iobase, &format!("{path}.iobase"))?;
                if iobase != 233 {
                    return Err(format!(
                        "{path}.iobase must be the Cloud Hypervisor v53 default 233 (0xe9) for restore"
                    ));
                }
            }
        }
    }
    Ok(())
}

// Cloud Hypervisor v53 `devices::net::MIN_MTU` (virtio-devices/src/net.rs)
// and the CHV/network L2 maximum, plus Cloud Hypervisor's default net MTU.
const MIN_NET_MTU: u64 = 1280;
const MAX_NET_MTU: u64 = 9000;
const DEFAULT_NET_MTU: u64 = 1500;

fn validate_pci_common_fields(
    object: &serde_json::Map<String, serde_json::Value>,
    path: &str,
    num_pci_segments: u64,
    iommu_segments: &[u64],
) -> Result<(), String> {
    let segment = normalized_u64(object, "pci_segment", 0);
    if segment >= num_pci_segments {
        return Err(format!(
            "{path}.pci_segment ({segment}) must be less than the number of PCI segments ({num_pci_segments})"
        ));
    }
    if iommu_segments.contains(&segment) && !normalized_bool(object, "iommu", false) {
        return Err(format!(
            "{path}.iommu must be true because pci_segment {segment} is in platform.iommu_segments"
        ));
    }
    if let Some(device_id) = object
        .get("pci_device_id")
        .and_then(serde_json::Value::as_u64)
    {
        // Cloud Hypervisor v53 `validate_pci_device_id`: ids are 0..32 with
        // 0 reserved for the PCI root device.
        if device_id == 0 || device_id >= 32 {
            return Err(format!(
                "{path}.pci_device_id must be in the range 1..=31 (0 is reserved for the root device)"
            ));
        }
    }
    Ok(())
}

fn validate_config_semantics(
    config: &serde_json::Map<String, serde_json::Value>,
    label: &str,
) -> Result<(), String> {
    let cpus = config
        .get("cpus")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| format!("{label}.cpus must be an object"))?;
    let boot_vcpus = normalized_u64(cpus, "boot_vcpus", 0);

    let memory = config
        .get("memory")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| format!("{label}.memory must be an object"))?;
    let memory_shared = normalized_bool(memory, "shared", false);
    let memory_hugepages = normalized_bool(memory, "hugepages", false);
    // Cloud Hypervisor v53 `VmConfig::backed_by_shared_memory`: zones are
    // unsupported on this restore path, so only shared/hugepages apply.
    let backed_by_shared_memory = memory_shared || memory_hugepages;
    let platform = config
        .get("platform")
        .and_then(serde_json::Value::as_object);
    let num_pci_segments = platform
        .map(|platform| normalized_u64(platform, "num_pci_segments", 1))
        .unwrap_or(1);
    let iommu_segments: Vec<u64> = platform
        .and_then(|platform| platform.get("iommu_segments"))
        .and_then(serde_json::Value::as_array)
        .map(|items| items.iter().filter_map(serde_json::Value::as_u64).collect())
        .unwrap_or_default();
    if let Some(balloon) = config.get("balloon").and_then(serde_json::Value::as_object) {
        validate_pci_common_fields(
            balloon,
            &format!("{label}.balloon"),
            num_pci_segments,
            &iommu_segments,
        )?;
        let memory_size = memory
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let balloon_size = balloon
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(u64::MAX);
        if memory_size == 0 || balloon_size >= memory_size {
            return Err(format!(
                "{label}.balloon.size ({balloon_size}) must be strictly less than {label}.memory.size ({memory_size})"
            ));
        }
    }

    // Cloud Hypervisor v53 `PayloadConfig::validate`: exactly one of firmware
    // or kernel is required. Firmware boots mutate/clear cmdline and initramfs
    // during validation, so reject that non-canonical form rather than
    // accepting a persisted/snapshot mismatch.
    let payload = config
        .get("payload")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| format!("{label}.payload is required"))?;
    let has_firmware = payload.contains_key("firmware");
    let has_kernel = payload.contains_key("kernel");
    match (has_firmware, has_kernel) {
        (true, true) => {
            return Err(format!(
                "{label}.payload must not specify both firmware and kernel"
            ));
        }
        (false, false) => {
            return Err(format!(
                "{label}.payload must specify either firmware or kernel"
            ));
        }
        _ => {}
    }
    if has_firmware && (payload.contains_key("cmdline") || payload.contains_key("initramfs")) {
        return Err(format!(
            "{label}.payload must not combine firmware with cmdline or initramfs (Cloud Hypervisor v53 clears them during validation)"
        ));
    }

    if let Some(disks) = config.get("disks").and_then(serde_json::Value::as_array) {
        for (index, disk) in disks.iter().enumerate() {
            let path = format!("{label}.disks[{index}]");
            let disk = disk
                .as_object()
                .ok_or_else(|| format!("{path} must be an object"))?;
            validate_pci_common_fields(disk, &path, num_pci_segments, &iommu_segments)?;
            let has_path = disk.contains_key("path");
            let has_socket = disk.contains_key("vhost_socket");
            if has_path && has_socket {
                return Err(format!(
                    "{path} must not specify both path and vhost_socket"
                ));
            }
            let vhost_user = normalized_bool(disk, "vhost_user", false);
            if disk.contains_key("rate_limit_group") {
                return Err(format!(
                    "{path}.rate_limit_group is invalid because rate_limit_groups are unsupported on this restore path"
                ));
            }
            if vhost_user {
                if !has_socket {
                    return Err(format!(
                        "{path}.vhost_socket is required when vhost_user is true"
                    ));
                }
                if has_path {
                    return Err(format!(
                        "{path}.path must not be set when vhost_user is true"
                    ));
                }
                if !backed_by_shared_memory {
                    return Err(format!(
                        "{path}.vhost_user requires shared or hugepage memory"
                    ));
                }
                if normalized_bool(disk, "iommu", false) {
                    return Err(format!(
                        "{path}.iommu is not supported with vhost_user disks"
                    ));
                }
                if disk.contains_key("rate_limiter_config") {
                    return Err(format!(
                        "{path}.rate_limiter_config is not supported with vhost_user disks"
                    ));
                }
            } else if !has_path {
                if has_socket {
                    return Err(format!(
                        "{path}.vhost_socket requires vhost_user to be true"
                    ));
                }
                return Err(format!("{path}.path is required"));
            }
            let num_queues = normalized_u64(disk, "num_queues", 1);
            if num_queues == 0 {
                return Err(format!("{path}.num_queues must be at least 1"));
            }
            if num_queues > boot_vcpus {
                return Err(format!(
                    "{path}.num_queues ({num_queues}) must not exceed boot_vcpus ({boot_vcpus})"
                ));
            }
            let queue_size = normalized_u64(disk, "queue_size", 128);
            if queue_size == 0 || !queue_size.is_power_of_two() {
                return Err(format!("{path}.queue_size must be a power of two"));
            }
            if queue_size <= 2 {
                return Err(format!(
                    "{path}.queue_size must be greater than the minimum block queue size (2)"
                ));
            }
            if let Some(serial) = disk.get("serial").and_then(serde_json::Value::as_str) {
                chv_hypervisor_api::validate_virtio_blk_serial(serial)
                    .map_err(|reason| format!("{path}.serial {reason}"))?;
            }
        }
    }

    if let Some(nets) = config.get("net").and_then(serde_json::Value::as_array) {
        for (index, net) in nets.iter().enumerate() {
            let path = format!("{label}.net[{index}]");
            let net = net
                .as_object()
                .ok_or_else(|| format!("{path} must be an object"))?;
            validate_pci_common_fields(net, &path, num_pci_segments, &iommu_segments)?;
            let num_queues = normalized_u64(net, "num_queues", 2);
            if num_queues < 2 {
                return Err(format!(
                    "{path}.num_queues must be at least 2 for virtio-net"
                ));
            }
            if !num_queues.is_multiple_of(2) {
                return Err(format!(
                    "{path}.num_queues must be even (RX/TX queue pairs)"
                ));
            }
            // Cloud Hypervisor v53 does not serialize net fds and any
            // deserialized non-null value becomes invalid `-1` descriptors;
            // normalization rejects non-null `fds` outright.
            if (num_queues / 2) > boot_vcpus {
                return Err(format!(
                    "{path}.num_queues/2 ({}) must not exceed boot_vcpus ({boot_vcpus})",
                    num_queues / 2
                ));
            }
            let queue_size = normalized_u64(net, "queue_size", 256);
            if queue_size == 0 || !queue_size.is_power_of_two() {
                return Err(format!("{path}.queue_size must be a power of two"));
            }
            let vhost_user = normalized_bool(net, "vhost_user", false);
            if vhost_user {
                if !backed_by_shared_memory {
                    return Err(format!(
                        "{path}.vhost_user requires shared or hugepage memory"
                    ));
                }
                if !net.contains_key("vhost_socket") {
                    return Err(format!(
                        "{path}.vhost_socket is required when vhost_user is true"
                    ));
                }
                if normalized_bool(net, "iommu", false) {
                    return Err(format!(
                        "{path}.iommu is not supported with vhost_user interfaces"
                    ));
                }
                if net.contains_key("rate_limiter_config") {
                    return Err(format!(
                        "{path}.rate_limiter_config is not supported with vhost_user interfaces"
                    ));
                }
            }
            if let Some(mtu) = net.get("mtu").and_then(serde_json::Value::as_u64) {
                if !(MIN_NET_MTU..=MAX_NET_MTU).contains(&mtu) {
                    return Err(format!(
                        "{path}.mtu must be within {MIN_NET_MTU}-{MAX_NET_MTU}"
                    ));
                }
            }
            let offload_csum = normalized_bool(net, "offload_csum", true);
            let offload_tso = normalized_bool(net, "offload_tso", true);
            let offload_ufo = normalized_bool(net, "offload_ufo", true);
            if !offload_csum && (offload_tso || offload_ufo) {
                return Err(format!(
                    "{path}.offload_csum=false requires offload_tso=false and offload_ufo=false"
                ));
            }
            let has_ip = net.contains_key("ip");
            let has_mask = net.contains_key("mask");
            if has_mask && !has_ip {
                return Err(format!(
                    "{path}.mask requires {path}.ip to also be provided"
                ));
            }
            if has_ip && !has_mask {
                return Err(format!(
                    "{path}.ip requires {path}.mask to also be provided"
                ));
            }
        }
    }

    // `rng` and `console` have non-Option defaults in v53 (`/dev/urandom` and
    // console Tty on PCI segment 0), so validate their PCI placement even
    // when normalization dropped the default-valued section.
    let empty_pci_defaults = serde_json::Map::new();
    let rng = config
        .get("rng")
        .and_then(serde_json::Value::as_object)
        .unwrap_or(&empty_pci_defaults);
    validate_pci_common_fields(
        rng,
        &format!("{label}.rng"),
        num_pci_segments,
        &iommu_segments,
    )?;
    let console = config
        .get("console")
        .and_then(serde_json::Value::as_object)
        .unwrap_or(&empty_pci_defaults);
    validate_pci_common_fields(
        console,
        &format!("{label}.console"),
        num_pci_segments,
        &iommu_segments,
    )?;
    if let Some(vsock) = config.get("vsock").and_then(serde_json::Value::as_object) {
        validate_pci_common_fields(
            vsock,
            &format!("{label}.vsock"),
            num_pci_segments,
            &iommu_segments,
        )?;
    }
    Ok(())
}

fn ensure_unsupported_empty(path: &str, value: &serde_json::Value) -> Result<(), String> {
    let empty = match value {
        serde_json::Value::Null => true,
        serde_json::Value::Bool(flag) => !flag,
        serde_json::Value::String(text) => text.is_empty(),
        serde_json::Value::Array(items) => items.is_empty(),
        serde_json::Value::Object(map) => map.is_empty(),
        _ => false,
    };
    if empty {
        Ok(())
    } else {
        Err(format!(
            "{path} is not supported for the confined snapshot restore path"
        ))
    }
}

fn normalize_config(
    value: &serde_json::Value,
    source: ConfigSource,
    label: &str,
) -> Result<serde_json::Value, String> {
    let object = as_object(value, label)?;
    if source == ConfigSource::Persisted
        && object.contains_key("landlock")
        && object.contains_key("landlock_enable")
    {
        return Err(format!(
            "{label} must not specify both legacy landlock and landlock_enable"
        ));
    }
    let mut out = serde_json::Map::new();
    for (key, value) in object {
        match key.as_str() {
            "cpus" => {
                let normalized = normalize_cpus(value, label)?;
                out.insert(key.clone(), normalized);
            }
            "memory" => {
                let normalized = normalize_memory(value, label)?;
                out.insert(key.clone(), normalized);
            }
            "payload" => {
                if let Some(normalized) = normalize_payload(value, label)? {
                    out.insert(key.clone(), normalized);
                }
            }
            "disks" => {
                let normalized = normalize_disks(value, label)?;
                if !normalized.is_empty() {
                    out.insert(key.clone(), serde_json::Value::Array(normalized));
                }
            }
            "net" => {
                let normalized = normalize_net(value, label)?;
                if !normalized.is_empty() {
                    out.insert(key.clone(), serde_json::Value::Array(normalized));
                }
            }
            "serial" => {
                if let Some(normalized) = normalize_console("serial", value, label)? {
                    out.insert(key.clone(), normalized);
                }
            }
            "console" => {
                if let Some(normalized) = normalize_console("console", value, label)? {
                    out.insert(key.clone(), normalized);
                }
            }
            "rng" => {
                if let Some(normalized) = normalize_rng(value, label)? {
                    out.insert(key.clone(), normalized);
                }
            }
            "vsock" => {
                if let Some(normalized) = normalize_vsock(value, label)? {
                    out.insert(key.clone(), normalized);
                }
            }
            "balloon" => {
                if let Some(normalized) = normalize_balloon(value, label)? {
                    out.insert(key.clone(), normalized);
                }
            }
            "tpm" => {
                if let Some(normalized) = normalize_tpm(value, source, label)? {
                    out.insert(key.clone(), normalized);
                }
            }
            "platform" => {
                if let Some(normalized) = normalize_platform(value, source, label)? {
                    out.insert(key.clone(), normalized);
                }
            }
            "debug_console" => validate_debug_console(value, label)?,
            "iommu" | "watchdog" | "pvpanic" | "landlock_enable" | "gdb" => {
                let flag = expect_bool(value, &format!("{label}.{key}"))?;
                if flag {
                    out.insert(key.clone(), serde_json::Value::Bool(true));
                }
            }
            "landlock" if source == ConfigSource::Persisted => {
                let flag = expect_bool(value, &format!("{label}.landlock"))?;
                if flag {
                    out.insert("landlock_enable".to_string(), serde_json::Value::Bool(true));
                }
            }
            other if UNSUPPORTED_SECTIONS.contains(&other) => {
                ensure_unsupported_empty(&format!("{label}.{other}"), value)?;
            }
            other => return Err(format!("{label}: unknown top-level key {other:?}")),
        }
    }
    if !out.contains_key("cpus") {
        return Err(format!("{label}.cpus is required"));
    }
    if !out.contains_key("memory") {
        return Err(format!("{label}.memory is required"));
    }
    validate_config_semantics(&out, label)?;
    let _ = collect_explicit_device_ids(&out, label)?;
    Ok(serde_json::Value::Object(out))
}

fn insert_explicit_device_id(
    ids: &mut BTreeSet<String>,
    id: &str,
    location: &str,
) -> Result<(), String> {
    if id.starts_with("__") {
        return Err(format!(
            "{location} has invalid device identifier {id:?}: identifiers starting with \"__\" are reserved"
        ));
    }
    if !ids.insert(id.to_string()) {
        return Err(format!("{location} has duplicate device identifier {id:?}"));
    }
    Ok(())
}

/// Collect explicit device identifiers in the same validation pass order as
/// Cloud Hypervisor v53 `VmConfig::validate`, rejecting reserved and duplicate
/// identifiers.
fn collect_explicit_device_ids(
    config: &serde_json::Map<String, serde_json::Value>,
    label: &str,
) -> Result<BTreeSet<String>, String> {
    let mut ids = BTreeSet::new();
    for section in ["disks", "net"] {
        if let Some(items) = config.get(section).and_then(serde_json::Value::as_array) {
            for (index, item) in items.iter().enumerate() {
                let Some(id) = item.get("id").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                insert_explicit_device_id(&mut ids, id, &format!("{label}.{section}[{index}].id"))?;
            }
        }
    }
    for section in ["rng", "console", "vsock", "balloon"] {
        let Some(id) = config
            .get(section)
            .and_then(|section| section.get("id"))
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        insert_explicit_device_id(&mut ids, id, &format!("{label}.{section}.id"))?;
    }
    Ok(ids)
}

fn next_auto_device_id(
    prefix: &str,
    counter: &mut usize,
    explicit_ids: &BTreeSet<String>,
) -> Result<String, String> {
    loop {
        let candidate = format!("{prefix}{counter}");
        *counter = counter
            .checked_add(1)
            .ok_or_else(|| "device identifier counter overflowed".to_string())?;
        if !explicit_ids.contains(&candidate) {
            return Ok(candidate);
        }
    }
}

fn reconcile_array_auto_ids(
    snapshot: &mut serde_json::Map<String, serde_json::Value>,
    persisted: &serde_json::Map<String, serde_json::Value>,
    section: &str,
    prefix: &str,
    counter: &mut usize,
    explicit_ids: &BTreeSet<String>,
) -> Result<(), String> {
    let Some(persisted_items) = persisted.get(section).and_then(serde_json::Value::as_array) else {
        return Ok(());
    };
    let Some(snapshot_items) = snapshot
        .get_mut(section)
        .and_then(serde_json::Value::as_array_mut)
    else {
        return Ok(());
    };
    if snapshot_items.len() != persisted_items.len() {
        return Ok(());
    }
    for (index, (snapshot_item, persisted_item)) in snapshot_items
        .iter_mut()
        .zip(persisted_items.iter())
        .enumerate()
    {
        let persisted_object = persisted_item
            .as_object()
            .ok_or_else(|| format!("persisted vm config.{section}[{index}] must be an object"))?;
        if persisted_object.contains_key("id") {
            continue;
        }
        let expected = next_auto_device_id(prefix, counter, explicit_ids)?;
        let snapshot_object = snapshot_item
            .as_object_mut()
            .ok_or_else(|| format!("snapshot config.{section}[{index}] must be an object"))?;
        match snapshot_object.get("id") {
            None => {}
            Some(serde_json::Value::String(actual)) if actual == &expected => {
                snapshot_object.remove("id");
            }
            Some(actual) => {
                return Err(format!(
                    "snapshot config.{section}[{index}].id {actual} does not match the Cloud Hypervisor v53 generated identifier {expected:?}"
                ));
            }
        }
    }
    Ok(())
}

fn reconcile_vsock_auto_id(
    snapshot: &mut serde_json::Map<String, serde_json::Value>,
    persisted: &serde_json::Map<String, serde_json::Value>,
    counter: &mut usize,
    explicit_ids: &BTreeSet<String>,
) -> Result<(), String> {
    let Some(persisted_object) = persisted
        .get("vsock")
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(());
    };
    if persisted_object.contains_key("id") {
        return Ok(());
    }
    let Some(snapshot_object) = snapshot
        .get_mut("vsock")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Ok(());
    };
    let expected = next_auto_device_id("_vsock", counter, explicit_ids)?;
    match snapshot_object.get("id") {
        None => {}
        Some(serde_json::Value::String(actual)) if actual == &expected => {
            snapshot_object.remove("id");
        }
        Some(actual) => {
            return Err(format!(
                "snapshot config.vsock.id {actual} does not match the Cloud Hypervisor v53 generated identifier {expected:?}"
            ));
        }
    }
    Ok(())
}

fn reconcile_net_host_mac(
    snapshot: &mut serde_json::Map<String, serde_json::Value>,
    persisted: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    let Some(persisted_items) = persisted.get("net").and_then(serde_json::Value::as_array) else {
        return Ok(());
    };
    let Some(snapshot_items) = snapshot
        .get_mut("net")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return Ok(());
    };
    if snapshot_items.len() != persisted_items.len() {
        return Ok(());
    }
    for (index, (snapshot_item, persisted_item)) in snapshot_items
        .iter_mut()
        .zip(persisted_items.iter())
        .enumerate()
    {
        let persisted_object = persisted_item
            .as_object()
            .ok_or_else(|| format!("persisted vm config.net[{index}] must be an object"))?;
        if persisted_object.contains_key("host_mac") {
            continue;
        }
        let snapshot_object = snapshot_item
            .as_object_mut()
            .ok_or_else(|| format!("snapshot config.net[{index}] must be an object"))?;
        let vhost_user = persisted_object
            .get("vhost_user")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if vhost_user {
            if snapshot_object.contains_key("host_mac") {
                return Err(format!(
                    "snapshot config.net[{index}].host_mac must not be synthesized for a vhost-user interface"
                ));
            }
        } else {
            // Cloud Hypervisor v53 fills `host_mac` from the tap device when
            // the persisted config leaves it unset. It is host-generated
            // runtime state, so accept a syntactically valid value (already
            // normalized) and compare the rest of the interface strictly.
            snapshot_object.remove("host_mac");
        }
    }
    Ok(())
}

fn reconcile_disk_live_mutations(
    snapshot: &mut serde_json::Map<String, serde_json::Value>,
    persisted: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    let Some(persisted_items) = persisted.get("disks").and_then(serde_json::Value::as_array) else {
        return Ok(());
    };
    let Some(snapshot_items) = snapshot
        .get_mut("disks")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return Ok(());
    };
    if snapshot_items.len() != persisted_items.len() {
        return Ok(());
    }
    for (index, (snapshot_item, persisted_item)) in snapshot_items
        .iter_mut()
        .zip(persisted_items.iter())
        .enumerate()
    {
        let persisted_object = persisted_item
            .as_object()
            .ok_or_else(|| format!("persisted vm config.disks[{index}] must be an object"))?;
        let snapshot_object = snapshot_item
            .as_object_mut()
            .ok_or_else(|| format!("snapshot config.disks[{index}] must be an object"))?;
        // An explicit persisted image_type is never auto-detected or mutated
        // by Cloud Hypervisor v53; keep it exact-match along with
        // backing_files.
        if persisted_object.contains_key("image_type") {
            continue;
        }
        let persisted_vhost_user = normalized_bool(persisted_object, "vhost_user", false);
        let snapshot_vhost_user = normalized_bool(snapshot_object, "vhost_user", false);
        // Cloud Hypervisor v53 only autodetects image_type in the non-vhost
        // disk path (`make_virtio_block_device`). A vhost-user disk keeps
        // ImageType::Unknown (normalized away) and never mutates
        // backing_files, so an explicit snapshot image_type there is a
        // mismatch.
        if persisted_vhost_user || snapshot_vhost_user {
            continue;
        }
        let Some(snapshot_image_type) = snapshot_object
            .get("image_type")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        let persisted_backing = normalized_bool(persisted_object, "backing_files", false);
        let snapshot_backing = normalized_bool(snapshot_object, "backing_files", false);
        if snapshot_image_type == "Qcow2" {
            if persisted_backing {
                if snapshot_backing {
                    return Err(format!(
                        "snapshot config.disks[{index}].backing_files was not cleared even though Cloud Hypervisor v53 disables backing_files when autodetecting a Qcow2 image"
                    ));
                }
                // Reconcile the live mutation back to the persisted shape:
                // autodetection changed Unknown->Qcow2 and true->false.
                snapshot_object.insert("backing_files".to_string(), serde_json::Value::Bool(true));
            } else if snapshot_backing {
                return Err(format!(
                    "snapshot config.disks[{index}].backing_files must be false when the image_type is autodetected as Qcow2"
                ));
            }
        } else if persisted_backing != snapshot_backing {
            return Err(format!(
                "snapshot config.disks[{index}].backing_files does not match persisted config for autodetected image_type {snapshot_image_type}"
            ));
        }
        snapshot_object.remove("image_type");
    }
    Ok(())
}

/// Reconcile the narrow set of runtime-only mutations Cloud Hypervisor v53
/// makes to its live `VmConfig` before writing `config.json` on snapshot:
/// auto-generated disk/net/vsock identifiers, tap-derived `net.host_mac`, and
/// disk `image_type`/`backing_files` autodetection. Explicit persisted
/// identifiers, host MACs, and disk image types remain exact-match.
fn reconcile_live_snapshot_mutations(
    snapshot: &mut serde_json::Value,
    persisted: &serde_json::Value,
) -> Result<(), String> {
    let persisted_object = persisted
        .as_object()
        .ok_or_else(|| "persisted vm config must be a JSON object".to_string())?;
    let snapshot_object = snapshot
        .as_object_mut()
        .ok_or_else(|| "snapshot config must be a JSON object".to_string())?;
    let explicit_ids = collect_explicit_device_ids(persisted_object, "persisted vm config")?;
    let mut counter = 0usize;
    reconcile_array_auto_ids(
        snapshot_object,
        persisted_object,
        "disks",
        "_disk",
        &mut counter,
        &explicit_ids,
    )?;
    reconcile_array_auto_ids(
        snapshot_object,
        persisted_object,
        "net",
        "_net",
        &mut counter,
        &explicit_ids,
    )?;
    reconcile_vsock_auto_id(
        snapshot_object,
        persisted_object,
        &mut counter,
        &explicit_ids,
    )?;
    reconcile_disk_live_mutations(snapshot_object, persisted_object)?;
    reconcile_net_host_mac(snapshot_object, persisted_object)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Path authorization / symlink component verification
// ---------------------------------------------------------------------------

const KNOWN_DEFAULT_PATH_STRINGS: &[&str] = &["/dev/urandom"];

fn key_is_path_bearing(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if lower == "profile" {
        return false;
    }
    matches!(
        lower.as_str(),
        "kernel" | "firmware" | "initramfs" | "src" | "vhost_socket"
    ) || lower.contains("path")
        || lower.contains("socket")
        || lower.contains("file")
        || lower.contains("dir")
}

fn string_is_path_like(text: &str) -> bool {
    text.starts_with('/')
        || text.starts_with("./")
        || text.starts_with("../")
        || text.contains("://")
}

fn collect_path_strings(
    value: &serde_json::Value,
    location: &str,
    path_context: bool,
    out: &mut BTreeSet<String>,
) -> Result<(), String> {
    match value {
        serde_json::Value::String(text) => {
            if path_context || string_is_path_like(text) {
                if !is_clean_absolute_path(text) {
                    return Err(format!(
                        "{location}: relative or malformed path string {text:?} is not allowed"
                    ));
                }
                out.insert(text.clone());
            }
        }
        serde_json::Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                collect_path_strings(item, &format!("{location}[{index}]"), path_context, out)?;
            }
        }
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                collect_path_strings(
                    child,
                    &format!("{location}.{key}"),
                    path_context || key_is_path_bearing(key),
                    out,
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn check_path_components_within_vm_dir(
    vm_dir_fd: &File,
    canonical_vm_dir: &Path,
    path_text: &str,
) -> Result<(), String> {
    let path = Path::new(path_text);
    let Ok(suffix) = path.strip_prefix(canonical_vm_dir) else {
        return Ok(());
    };
    let mut components: Vec<&str> = Vec::new();
    for component in suffix.components() {
        match component {
            Component::Normal(part) => components.push(
                part.to_str()
                    .ok_or_else(|| format!("path {path_text:?} component is not valid UTF-8"))?,
            ),
            _ => {
                return Err(format!(
                    "path {path_text:?} contains an invalid component under the vm directory"
                ));
            }
        }
    }
    if components.is_empty() {
        return Ok(());
    }
    let last_index = components.len() - 1;
    let mut opened_dirs: Vec<File> = Vec::new();
    let mut parent_fd = vm_dir_fd.as_raw_fd();
    for (index, name) in components.iter().enumerate() {
        if index < last_index {
            match openat_dir_child_raw(parent_fd, name) {
                Ok(next) => {
                    parent_fd = next.as_raw_fd();
                    opened_dirs.push(next);
                }
                Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
                Err(error)
                    if matches!(
                        error.raw_os_error(),
                        Some(libc::ELOOP) | Some(libc::ENOTDIR)
                    ) =>
                {
                    return Err(format!(
                        "path {path_text:?} traverses a symlink or non-directory component"
                    ));
                }
                Err(error) => {
                    return Err(format!(
                        "cannot verify path component for {path_text:?}: {error}"
                    ));
                }
            }
        } else {
            match fstatat_nofollow(parent_fd, name) {
                Ok(Some(stat)) => {
                    if stat_is_type(&stat, libc::S_IFLNK) {
                        return Err(format!("path {path_text:?} leaf must not be a symlink"));
                    }
                    if !(stat_is_type(&stat, libc::S_IFREG) || stat_is_type(&stat, libc::S_IFSOCK))
                    {
                        return Err(format!(
                            "path {path_text:?} leaf must be a regular file, socket, or absent"
                        ));
                    }
                }
                Ok(None) => return Ok(()),
                Err(error) => {
                    return Err(format!("cannot verify path {path_text:?}: {error}"));
                }
            }
        }
    }
    Ok(())
}

/// Validate that the live VMM's `vm.info` platform section matches the
/// persisted authorized `vm-config.json` platform section.
///
/// Both sides are normalized through the strict PlatformConfig allowlist using
/// the persisted-config source (so legacy aliases are canonicalized and
/// `kvm_hyperv` is ignored for comparison while unknown/malformed keys fail
/// closed). Absent and null platform sections compare equal.
pub fn validate_live_platform_matches_persisted(
    live_platform: Option<&serde_json::Value>,
    persisted_config: &serde_json::Value,
) -> Result<(), String> {
    if !persisted_config.is_object() {
        return Err("persisted vm config must be a JSON object".to_string());
    }
    let null = serde_json::Value::Null;
    let live = normalize_platform(
        live_platform.unwrap_or(&null),
        ConfigSource::Persisted,
        "live vm info",
    )?;
    let persisted = normalize_platform(
        persisted_config.get("platform").unwrap_or(&null),
        ConfigSource::Persisted,
        "persisted vm config",
    )?;
    if live != persisted {
        return Err(format!(
            "live vm platform does not match persisted authorized platform: live={live:?} persisted={persisted:?}"
        ));
    }
    Ok(())
}

/// Validate that the live VMM's `vm.info` platform section matches the
/// authoritative VM definition platform identity.
///
/// `Some(identity)` requires the normalized live platform to carry exactly the
/// identity's UUID, the VM-id serial number, and matching optional OEM strings
/// (an empty OEM list matches an absent or empty live value). `None` requires
/// the live platform to carry no SMBIOS identity fields. Malformed/unknown live
/// platform shapes fail closed.
pub fn validate_live_platform_matches_identity(
    live_platform: Option<&serde_json::Value>,
    vm_id: &str,
    identity: Option<&chv_common::platform::PlatformIdentity>,
) -> Result<(), String> {
    let null = serde_json::Value::Null;
    let live = normalize_platform(
        live_platform.unwrap_or(&null),
        ConfigSource::Persisted,
        "live vm info",
    )?;
    validate_normalized_platform_matches_identity(live.as_ref(), vm_id, identity)
}

/// Validate that the persisted authorized `vm-config.json` platform section
/// matches the VM's durable platform identity.
pub fn validate_persisted_platform_matches_identity(
    persisted_config: &serde_json::Value,
    vm_id: &str,
    identity: Option<&chv_common::platform::PlatformIdentity>,
) -> Result<(), String> {
    if !persisted_config.is_object() {
        return Err("persisted vm config must be a JSON object".to_string());
    }
    let null = serde_json::Value::Null;
    let persisted = normalize_platform(
        persisted_config.get("platform").unwrap_or(&null),
        ConfigSource::Persisted,
        "persisted vm config",
    )?;
    validate_normalized_platform_matches_identity(persisted.as_ref(), vm_id, identity)
}

fn validate_normalized_platform_matches_identity(
    normalized_platform: Option<&serde_json::Value>,
    vm_id: &str,
    identity: Option<&chv_common::platform::PlatformIdentity>,
) -> Result<(), String> {
    let object = normalized_platform
        .and_then(serde_json::Value::as_object)
        .cloned()
        .unwrap_or_default();
    match identity {
        Some(identity) => {
            let uuid = object
                .get("system_uuid")
                .and_then(serde_json::Value::as_str);
            if uuid != Some(identity.uuid.as_str()) {
                return Err(format!(
                    "vm platform system_uuid {uuid:?} does not match definition uuid {:?}",
                    identity.uuid
                ));
            }
            let serial = object
                .get("system_serial_number")
                .and_then(serde_json::Value::as_str);
            if serial != Some(vm_id) {
                return Err(format!(
                    "vm platform system_serial_number {serial:?} does not match vm id {vm_id:?}"
                ));
            }
            let oem_matches = if identity.oem_strings.is_empty() {
                match object.get("oem_strings") {
                    None | Some(serde_json::Value::Null) => true,
                    Some(serde_json::Value::Array(items)) => items.is_empty(),
                    Some(_) => false,
                }
            } else {
                object
                    .get("oem_strings")
                    .and_then(serde_json::Value::as_array)
                    .map(|entries| {
                        entries.len() == identity.oem_strings.len()
                            && entries
                                .iter()
                                .zip(&identity.oem_strings)
                                .all(|(value, expected)| value.as_str() == Some(expected.as_str()))
                    })
                    .unwrap_or(false)
            };
            if !oem_matches {
                return Err(format!(
                    "vm platform oem_strings {:?} do not match definition oem_strings {:?}",
                    object.get("oem_strings"),
                    identity.oem_strings
                ));
            }
            Ok(())
        }
        None => {
            for key in ["system_uuid", "system_serial_number", "oem_strings"] {
                if object.contains_key(key) {
                    return Err(format!(
                        "vm platform carries {key} but the definition has no platform identity"
                    ));
                }
            }
            Ok(())
        }
    }
}

/// Strictly parsed compute reservation carried by a Cloud Hypervisor payload
/// config (`vm-config.json` or snapshot `config.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigComputeReservation {
    pub vcpus: u32,
    pub memory_bytes: u64,
    pub max_vcpus: u32,
    pub max_memory_bytes: u64,
    pub memory_hotplug_method: Option<cellhv_core_types::MemoryHotplugMethod>,
}

impl ConfigComputeReservation {
    pub const fn has_reservation(self) -> bool {
        self.max_vcpus > self.vcpus
            || self.max_memory_bytes > self.memory_bytes
            || self.memory_hotplug_method.is_some()
    }
}

/// Parse and strictly validate the compute reservation from a Cloud
/// Hypervisor payload config without accepting or stripping any reservation
/// field. Unreserved historical configs (`max_vcpus == boot_vcpus`, no memory
/// hotplug keys, or Cloud Hypervisor's default `hotplug_method: "Acpi"`
/// without `hotplug_size`) normalize to an unreserved result.
pub fn persisted_compute_reservation_from_config(
    config: &serde_json::Value,
) -> Result<ConfigComputeReservation, String> {
    let object = as_object(config, "vm config")?;
    let cpus_value = object
        .get("cpus")
        .ok_or_else(|| "vm config.cpus is required".to_string())?;
    let memory_value = object
        .get("memory")
        .ok_or_else(|| "vm config.memory is required".to_string())?;
    let cpus = normalize_cpus(cpus_value, "vm config")?;
    let memory = normalize_memory(memory_value, "vm config")?;
    let vcpus = cpus
        .get("boot_vcpus")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| "vm config.cpus.boot_vcpus is invalid".to_string())?;
    let max_vcpus = cpus
        .get("max_vcpus")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| "vm config.cpus.max_vcpus is invalid".to_string())?;
    let memory_bytes = memory
        .get("size")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "vm config.memory.size is invalid".to_string())?;
    let hotplug_size = memory
        .get("hotplug_size")
        .and_then(serde_json::Value::as_u64);
    let memory_hotplug_method = memory
        .get("hotplug_method")
        .map(|value| match value.as_str() {
            Some("Acpi") => Ok(cellhv_core_types::MemoryHotplugMethod::Acpi),
            Some("VirtioMem") => Err(format!(
                "vm config.memory.hotplug_method VirtioMem is unsupported in B4.1 ({})",
                cellhv_core_types::COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED
            )),
            _ => Err("vm config.memory.hotplug_method is invalid".to_string()),
        })
        .transpose()?;
    let max_memory_bytes = match (hotplug_size, memory_hotplug_method) {
        (None, None) => memory_bytes,
        (Some(hotplug_size), Some(cellhv_core_types::MemoryHotplugMethod::Acpi)) => memory_bytes
            .checked_add(hotplug_size)
            .filter(|max| *max <= cellhv_core_types::MAX_SUPPORTED_MEMORY_BYTES)
            .ok_or_else(|| {
                "vm config ACPI reservation ceiling overflows or exceeds the reviewed 1 TiB ceiling"
                    .to_string()
            })?,
        _ => {
            return Err(
                "vm config memory reservation has incoherent method/hotplug_size".to_string(),
            )
        }
    };
    Ok(ConfigComputeReservation {
        vcpus,
        memory_bytes,
        max_vcpus,
        max_memory_bytes,
        memory_hotplug_method,
    })
}

/// Require the persisted `vm-config.json` compute reservation to equal the
/// durable Core definition exactly. Used by Core snapshot restore before any
/// marker write or hypervisor effect; never repairs or downgrades capacity.
pub fn validate_persisted_compute_reservation_matches_definition(
    persisted_config: &serde_json::Value,
    compute: &cellhv_core_types::ComputeSpec,
) -> Result<(), String> {
    compute
        .validate()
        .map_err(|error| format!("durable compute definition is invalid: {error}"))?;
    let parsed = persisted_compute_reservation_from_config(persisted_config)?;
    let expected = ConfigComputeReservation {
        vcpus: compute.vcpus,
        memory_bytes: compute.memory_bytes,
        max_vcpus: compute.effective_max_vcpus(),
        max_memory_bytes: compute.effective_max_memory_bytes(),
        memory_hotplug_method: compute.memory_hotplug_method,
    };
    if parsed != expected {
        return Err(format!(
            "{}: persisted vm config compute reservation {:?} does not match durable definition compute reservation {:?}",
            cellhv_core_types::COMPUTE_RESERVATION_CONFIG_MISMATCH,
            parsed,
            expected
        ));
    }
    Ok(())
}

/// Cross-check a restored snapshot's `config.json` against the VM's authorized
/// persisted `vm-config.json`.
///
/// Both configurations are parsed through a strict allowlisted Cloud
/// Hypervisor `VmConfig` normalizer (defaults stripped, unsupported sections
/// rejected, unknown keys rejected) and must be semantically equal. Every
/// path-bearing string must be a clean absolute path authorized by the
/// persisted config or a known normalized default, and every path under the
/// real VM runtime directory is checked component-by-component for symlinks
/// through a pinned vm directory fd.
pub fn validate_snapshot_config_against_persisted(
    snapshot_config: &serde_json::Value,
    persisted_config: &serde_json::Value,
    vm_dir: &Path,
) -> Result<(), String> {
    if !snapshot_config.is_object() {
        return Err("snapshot config must be a JSON object".to_string());
    }
    if !persisted_config.is_object() {
        return Err("persisted vm config must be a JSON object".to_string());
    }
    let normalized_snapshot =
        normalize_config(snapshot_config, ConfigSource::Snapshot, "snapshot config")?;
    let normalized_persisted = normalize_config(
        persisted_config,
        ConfigSource::Persisted,
        "persisted vm config",
    )?;
    let mut normalized_snapshot = normalized_snapshot;
    reconcile_live_snapshot_mutations(&mut normalized_snapshot, &normalized_persisted)?;
    if normalized_snapshot != normalized_persisted {
        return Err(format!(
            "snapshot config does not match persisted authorized config after strict normalization: snapshot={normalized_snapshot} persisted={normalized_persisted}"
        ));
    }

    let vm_dir_fd = open_dir_chain_detailed(vm_dir)
        .map_err(|error| dir_open_error_to_string(error, "vm runtime dir"))?;
    let canonical_vm_dir = absolute_clean_path(vm_dir, "vm runtime dir")?;

    let mut snapshot_paths = BTreeSet::new();
    collect_path_strings(
        snapshot_config,
        "snapshot config",
        false,
        &mut snapshot_paths,
    )?;
    let mut persisted_paths = BTreeSet::new();
    collect_path_strings(
        persisted_config,
        "persisted vm config",
        false,
        &mut persisted_paths,
    )?;
    let mut allowed = persisted_paths.clone();
    for known in KNOWN_DEFAULT_PATH_STRINGS {
        allowed.insert((*known).to_string());
    }
    for path in &snapshot_paths {
        if !allowed.contains(path) {
            return Err(format!(
                "snapshot config references an unauthorized path {path:?}"
            ));
        }
    }
    for path in snapshot_paths.iter().chain(persisted_paths.iter()) {
        check_path_components_within_vm_dir(&vm_dir_fd, &canonical_vm_dir, path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::symlink;

    fn temp_vm_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        std::fs::create_dir_all(dir.path().join("vm")).unwrap();
        dir
    }

    #[test]
    fn write_read_clear_round_trip_is_atomic_and_durable() {
        let dir = temp_vm_dir();
        let vm_dir = dir.path().join("vm");
        assert_eq!(read_marker(&vm_dir).unwrap(), None);
        let marker = RestoreMarker {
            phase: RestorePhase::RestoreIntent,
            snapshot_path: "/var/lib/chv/vms/vm-1/snapshots/snap-1".to_string(),
            restore_options: Default::default(),
        };
        write_marker(&vm_dir, &marker).unwrap();
        assert_eq!(read_marker(&vm_dir).unwrap(), Some(marker.clone()));
        let names: Vec<_> = std::fs::read_dir(&vm_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![RESTORE_MARKER_FILE.to_string()]);
        let next = RestoreMarker {
            phase: RestorePhase::RestoredPaused,
            snapshot_path: marker.snapshot_path.clone(),
            restore_options: Default::default(),
        };
        write_marker(&vm_dir, &next).unwrap();
        assert_eq!(read_marker(&vm_dir).unwrap(), Some(next));
        clear_marker(&vm_dir).unwrap();
        assert_eq!(read_marker(&vm_dir).unwrap(), None);
        clear_marker(&vm_dir).unwrap();
    }

    #[test]
    fn malformed_unknown_and_oversized_markers_fail_closed() {
        let dir = temp_vm_dir();
        let vm_dir = dir.path().join("vm");
        let path = marker_path(&vm_dir);
        for bad in [
            "",
            "not json",
            "{}",
            r#"{"phase":"unknown","snapshot_path":"/a/b"}"#,
            r#"{"phase":"restore_intent","snapshot_path":"/a/b","extra":1}"#,
            r#"{"phase":"restore_intent","snapshot_path":"relative"}"#,
            r#"{"phase":"restore_intent","snapshot_path":"/a/../b"}"#,
            r#"{"phase":"restore_intent","snapshot_path":"/a//b"}"#,
            r#"{"phase":"restore_intent","snapshot_path":"/a/"}"#,
            r#"{"phase":"restore_intent","snapshot_path":"/var\\foo/snap"}"#,
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(
                matches!(read_marker(&vm_dir), Err(MarkerReadError::Invalid(_))),
                "malformed marker {bad:?} must be rejected"
            );
        }
        let huge = vec![b'x'; MAX_MARKER_BYTES as usize + 1];
        std::fs::write(&path, huge).unwrap();
        assert!(matches!(
            read_marker(&vm_dir),
            Err(MarkerReadError::Invalid(_))
        ));
    }

    #[test]
    fn symlink_marker_is_rejected_not_followed() {
        let dir = temp_vm_dir();
        let vm_dir = dir.path().join("vm");
        let target = dir.path().join("target.json");
        let original = r#"{"phase":"restored_paused","snapshot_path":"/a/b"}"#;
        std::fs::write(&target, original).unwrap();
        symlink(&target, marker_path(&vm_dir)).unwrap();
        assert!(matches!(
            read_marker(&vm_dir),
            Err(MarkerReadError::Invalid(_))
        ));
        assert!(matches!(
            write_marker(
                &vm_dir,
                &RestoreMarker {
                    phase: RestorePhase::RestoreIntent,
                    snapshot_path: "/a/b".to_string(),
                    restore_options: Default::default(),
                }
            ),
            Err(MarkerReadError::Invalid(_))
        ));
        assert!(matches!(
            clear_marker(&vm_dir),
            Err(MarkerReadError::Invalid(_))
        ));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), original);
    }

    #[test]
    fn marker_requires_a_real_vm_directory() {
        let dir = temp_vm_dir();
        let link = dir.path().join("vm-link");
        symlink(dir.path().join("vm"), &link).unwrap();
        let marker = RestoreMarker {
            phase: RestorePhase::Resuming,
            snapshot_path: "/a/b".to_string(),
            restore_options: Default::default(),
        };
        assert!(matches!(
            write_marker(&link, &marker),
            Err(MarkerReadError::Invalid(_))
        ));
        assert!(matches!(
            read_marker(&link),
            Err(MarkerReadError::Invalid(_))
        ));
        assert!(matches!(
            clear_marker(&link),
            Err(MarkerReadError::Invalid(_))
        ));
    }

    fn real_temp_dir() -> tempfile::TempDir {
        tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap()
    }

    fn base_persisted(vm_dir: &Path) -> serde_json::Value {
        json!({
            "cpus": { "boot_vcpus": 1, "max_vcpus": 1 },
            "memory": { "size": 1024 },
            "payload": { "kernel": "/kernel" },
            "disks": [],
            "net": [],
            "serial": {
                "mode": "Socket",
                "socket": vm_dir.join("serial.sock").to_string_lossy(),
            },
            "console": { "mode": "Off" },
        })
    }

    fn full_ch_default_config(vm_dir: &Path) -> serde_json::Value {
        json!({
            "cpus": {
                "boot_vcpus": 1,
                "max_vcpus": 1,
                "topology": {
                    "threads_per_core": 1,
                    "cores_per_die": 1,
                    "dies_per_package": 1,
                    "packages": 1,
                },
                "kvm_hyperv": false,
                "max_phys_bits": 46,
                "features": { "amx": false },
                "nested": true,
                "core_scheduling": "Vm",
                "profile": "Host",
            },
            "memory": {
                "size": 1024,
                "mergeable": false,
                "hotplug_method": "Acpi",
                "shared": false,
                "hugepages": false,
                "prefault": false,
                "reserve": false,
                "thp": true,
            },
            "payload": { "kernel": "/kernel" },
            "disks": [],
            "net": [],
            "rng": { "pci_segment": 0, "src": "/dev/urandom" },
            "serial": {
                "mode": "Socket",
                "socket": vm_dir.join("serial.sock").to_string_lossy(),
            },
            "console": { "mode": "Off", "pci_segment": 0 },
            "debug_console": { "mode": "Off", "iobase": 233 },
            "pvpanic": false,
            "iommu": false,
            "watchdog": false,
            "landlock_enable": false,
        })
    }

    fn config_vm_fixture() -> (tempfile::TempDir, PathBuf) {
        let dir = real_temp_dir();
        let base = fs::canonicalize(dir.path()).unwrap();
        let vm_dir = base.join("runtime").join("vms").join("vm-1");
        fs::create_dir_all(&vm_dir).unwrap();
        (dir, vm_dir)
    }

    struct SnapshotCtx {
        _dir: tempfile::TempDir,
        runtime: PathBuf,
        vm_dir: PathBuf,
        snapshot: PathBuf,
    }

    fn snapshot_ctx(vm_id: &str) -> SnapshotCtx {
        let dir = real_temp_dir();
        let base = fs::canonicalize(dir.path()).unwrap();
        let runtime = base.join("runtime");
        let vm_dir = runtime.join("vms").join(vm_id);
        let snapshot = vm_dir.join("snapshots").join("snap-1");
        fs::create_dir_all(&snapshot).unwrap();
        let config = base_persisted(&vm_dir);
        fs::write(
            snapshot.join(SNAPSHOT_CONFIG_FILE),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        fs::write(snapshot.join(SNAPSHOT_STATE_FILE), br#"{"vcpus":{}}"#).unwrap();
        fs::write(snapshot.join(SNAPSHOT_MEMORY_RANGES_FILE), b"memory").unwrap();
        SnapshotCtx {
            _dir: dir,
            runtime,
            vm_dir,
            snapshot,
        }
    }

    #[test]
    fn is_safe_vm_id_is_strict() {
        for good in ["vm-1", "a_b.c", "VM_2.test", "vm.3-x"] {
            assert!(is_safe_vm_id(good), "{good:?} should be accepted");
        }
        for bad in [
            "", " ", "a b", "a\nb", "a\tb", "a/b", "a\\b", "..", ".", "a..b", "aéb", "a:b",
        ] {
            assert!(!is_safe_vm_id(bad), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn validate_snapshot_path_rejects_backslash_and_malformed_separators() {
        assert!(validate_snapshot_path("/var/foo/snap").is_ok());
        for bad in [
            "",
            "relative/snap",
            "\\snap",
            "/var\\foo/snap",
            "/var//foo/snap",
            "/var/./foo",
            "/var/../foo",
            "/var/foo/",
            "/",
            "/var/foo\0snap",
        ] {
            assert!(
                matches!(
                    validate_snapshot_path(bad),
                    Err(MarkerReadError::Invalid(_))
                ),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn validate_clean_snapshot_request_uses_strict_leaf_ids() {
        assert!(validate_clean_snapshot_request("snap-1").is_ok());
        assert!(validate_clean_snapshot_request("/var/lib/chv/snapshots/snap-1").is_ok());
        for bad in [
            "",
            " ",
            "bad name",
            "bad\nname",
            "a..b",
            "aéb",
            ".",
            "..",
            "../x",
            "a/b",
            "a\\b",
            "snap/",
            "/var/lib/chv/snapshots/bad name",
            "/var/lib/chv/snapshots/a..b",
            "/var/lib/chv/snapshots/../escape",
            "/var/lib/chv/snapshots/a\\b",
        ] {
            assert!(
                validate_clean_snapshot_request(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn resolve_new_snapshot_destination_accepts_relative_and_absolute_and_creates_leaf() {
        let dir = temp_vm_dir();
        let runtime = dir.path().join("runtime");
        // Relative bare name creates missing runtime/vms/vm/snapshots and the
        // destination leaf atomically with mkdirat.
        let relative = resolve_new_snapshot_destination(&runtime, "vm-1", "snap-1").unwrap();
        assert_eq!(
            relative,
            runtime
                .join("vms")
                .join("vm-1")
                .join("snapshots")
                .join("snap-1")
        );
        assert!(relative.parent().unwrap().is_dir());
        assert!(
            relative.is_dir(),
            "the destination leaf must be atomically pre-created for the hypervisor"
        );

        // Re-resolving the same leaf (including absolute shape) is refused as
        // pre-existing, never reused or coalesced.
        let absolute_text = relative.to_string_lossy().into_owned();
        assert!(matches!(
            resolve_new_snapshot_destination(&runtime, "vm-1", &absolute_text),
            Err(SnapshotDestinationError::Invalid(_))
        ));
        assert!(matches!(
            resolve_new_snapshot_destination(&runtime, "vm-1", "snap-1"),
            Err(SnapshotDestinationError::Invalid(_))
        ));

        // The absolute shape for a fresh leaf under the same root is accepted
        // and creates that leaf.
        let absolute_fresh = runtime
            .join("vms")
            .join("vm-1")
            .join("snapshots")
            .join("snap-2");
        let absolute =
            resolve_new_snapshot_destination(&runtime, "vm-1", &absolute_fresh.to_string_lossy())
                .unwrap();
        assert_eq!(absolute, absolute_fresh);
        assert!(absolute.is_dir());
    }

    #[test]
    fn resolve_new_snapshot_destination_concurrent_creator_has_exactly_one_winner() {
        let dir = temp_vm_dir();
        let runtime = dir.path().join("runtime");
        // Pre-create the root chain so the race is on the leaf mkdirat.
        let snapshots = runtime.join("vms").join("vm-1").join("snapshots");
        fs::create_dir_all(&snapshots).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let results = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    let runtime = &runtime;
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        resolve_new_snapshot_destination(runtime, "vm-1", "snap-race")
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "mkdirat must let exactly one concurrent creator claim the leaf: {results:?}"
        );
        assert!(
            results
                .iter()
                .filter_map(|r| r.as_ref().err())
                .all(|error| matches!(error, SnapshotDestinationError::Invalid(_))),
            "the loser must be refused as pre-existing: {results:?}"
        );
        assert!(snapshots.join("snap-race").is_dir());
    }

    #[test]
    fn cleanup_empty_snapshot_destination_removes_only_provably_empty_leaf() {
        let ctx = snapshot_ctx("vm-1");
        // Missing runtime tree is never created by cleanup.
        let missing_runtime = ctx.runtime.parent().unwrap().join("missing-runtime");
        assert_eq!(
            cleanup_empty_snapshot_destination(&missing_runtime, "vm-1", "snap-1").unwrap(),
            SnapshotDestinationCleanup::Missing
        );
        assert!(!missing_runtime.exists());

        // Empty leaf created by resolution is removed and stays missing on a
        // repeated cleanup.
        let leaf = resolve_new_snapshot_destination(&ctx.runtime, "vm-1", "snap-empty").unwrap();
        assert!(leaf.is_dir());
        assert_eq!(
            cleanup_empty_snapshot_destination(&ctx.runtime, "vm-1", "snap-empty").unwrap(),
            SnapshotDestinationCleanup::Removed
        );
        assert!(!leaf.exists());
        assert_eq!(
            cleanup_empty_snapshot_destination(&ctx.runtime, "vm-1", "snap-empty").unwrap(),
            SnapshotDestinationCleanup::Missing
        );

        // A leaf with any partial artifact is preserved untouched.
        let partial =
            resolve_new_snapshot_destination(&ctx.runtime, "vm-1", "snap-partial").unwrap();
        fs::write(partial.join("memory-ranges"), b"partial").unwrap();
        assert_eq!(
            cleanup_empty_snapshot_destination(&ctx.runtime, "vm-1", "snap-partial").unwrap(),
            SnapshotDestinationCleanup::Preserved
        );
        assert_eq!(fs::read(partial.join("memory-ranges")).unwrap(), b"partial");

        // A regular-file leaf is preserved.
        let file_leaf = ctx.vm_dir.join("snapshots").join("snap-file");
        fs::write(&file_leaf, b"occupied").unwrap();
        assert_eq!(
            cleanup_empty_snapshot_destination(&ctx.runtime, "vm-1", "snap-file").unwrap(),
            SnapshotDestinationCleanup::Preserved
        );
        assert_eq!(fs::read(&file_leaf).unwrap(), b"occupied");

        // A symlink leaf is never followed or removed, even when its target is
        // an empty directory.
        let outside = ctx.vm_dir.join("outside-empty");
        fs::create_dir(&outside).unwrap();
        let link_leaf = ctx.vm_dir.join("snapshots").join("snap-link");
        symlink(&outside, &link_leaf).unwrap();
        assert_eq!(
            cleanup_empty_snapshot_destination(&ctx.runtime, "vm-1", "snap-link").unwrap(),
            SnapshotDestinationCleanup::Preserved
        );
        assert!(link_leaf.symlink_metadata().is_ok());
        assert!(outside.is_dir());

        // A symlinked ancestor fails closed and never touches the target.
        let linked_runtime = ctx.runtime.parent().unwrap().join("runtime-link");
        let target_runtime = ctx.runtime.parent().unwrap().join("target-runtime");
        fs::create_dir_all(
            target_runtime
                .join("vms")
                .join("vm-1")
                .join("snapshots")
                .join("snap-target"),
        )
        .unwrap();
        symlink(&target_runtime, &linked_runtime).unwrap();
        assert!(matches!(
            cleanup_empty_snapshot_destination(&linked_runtime, "vm-1", "snap-target"),
            Err(SnapshotDestinationError::Invalid(_))
        ));
        assert!(target_runtime
            .join("vms")
            .join("vm-1")
            .join("snapshots")
            .join("snap-target")
            .is_dir());
    }

    #[test]
    fn resolve_new_snapshot_destination_refuses_invalid_without_creating_directories() {
        let dir = temp_vm_dir();
        let runtime = dir.path().join("runtime");
        for (vm_id, requested) in [
            ("../vm", "snap-1"),
            ("vm-1", "../escape"),
            ("vm-1", "/tmp/escape"),
            ("vm-1", "a/b"),
            ("vm-1", ".."),
            ("vm-1", ""),
            ("vm-1", "bad name"),
            ("vm-1", "/var/lib/chv/snapshots/escape"),
            ("vm-1", "vm-1/snap-1"),
        ] {
            let error = resolve_new_snapshot_destination(&runtime, vm_id, requested)
                .expect_err("invalid request must be refused");
            assert!(
                matches!(error, SnapshotDestinationError::Invalid(_)),
                "{vm_id:?}/{requested:?} must be Invalid, got {error:?}"
            );
        }
        assert!(
            !runtime.exists(),
            "invalid requests must not create the runtime or snapshot root"
        );
    }

    #[test]
    fn resolve_new_snapshot_destination_refuses_existing_leaf_and_symlink_components() {
        let ctx = snapshot_ctx("vm-1");
        let existing = ctx.vm_dir.join("snapshots").join("snap-existing");
        fs::create_dir(&existing).unwrap();
        assert!(matches!(
            resolve_new_snapshot_destination(&ctx.runtime, "vm-1", "snap-existing"),
            Err(SnapshotDestinationError::Invalid(_))
        ));
        let file_leaf = ctx.vm_dir.join("snapshots").join("snap-file");
        fs::write(&file_leaf, b"occupied").unwrap();
        assert!(matches!(
            resolve_new_snapshot_destination(&ctx.runtime, "vm-1", "snap-file"),
            Err(SnapshotDestinationError::Invalid(_))
        ));
        let symlink_leaf = ctx.vm_dir.join("snapshots").join("snap-link");
        symlink(
            ctx.vm_dir.join("snapshots").join("snap-existing"),
            &symlink_leaf,
        )
        .unwrap();
        assert!(matches!(
            resolve_new_snapshot_destination(&ctx.runtime, "vm-1", "snap-link"),
            Err(SnapshotDestinationError::Invalid(_))
        ));
        assert!(
            symlink_leaf.symlink_metadata().is_ok(),
            "refusing the symlink leaf must not remove or replace it"
        );

        // Symlinked runtime_dir itself.
        let ctx = snapshot_ctx("vm-1");
        let base = ctx.runtime.parent().unwrap().to_path_buf();
        let runtime_link = base.join("runtime-link");
        symlink(&ctx.runtime, &runtime_link).unwrap();
        assert!(matches!(
            resolve_new_snapshot_destination(&runtime_link, "vm-1", "snap-new"),
            Err(SnapshotDestinationError::Invalid(_))
        ));

        // Symlinked vms ancestor.
        let ctx = snapshot_ctx("vm-1");
        let runtime = &ctx.runtime;
        let real_vms = runtime.join("real-vms");
        fs::rename(runtime.join("vms"), &real_vms).unwrap();
        symlink(&real_vms, runtime.join("vms")).unwrap();
        assert!(matches!(
            resolve_new_snapshot_destination(runtime, "vm-1", "snap-new"),
            Err(SnapshotDestinationError::Invalid(_))
        ));

        // Symlinked vm_id ancestor.
        let ctx = snapshot_ctx("vm-1");
        symlink(
            ctx.runtime.join("vms").join("vm-1"),
            ctx.runtime.join("vms").join("vm-2"),
        )
        .unwrap();
        assert!(matches!(
            resolve_new_snapshot_destination(&ctx.runtime, "vm-2", "snap-new"),
            Err(SnapshotDestinationError::Invalid(_))
        ));

        // Symlinked snapshots ancestor.
        let ctx = snapshot_ctx("vm-1");
        let real_snapshots = ctx.runtime.join("real-snapshots");
        fs::rename(ctx.vm_dir.join("snapshots"), &real_snapshots).unwrap();
        symlink(&real_snapshots, ctx.vm_dir.join("snapshots")).unwrap();
        assert!(matches!(
            resolve_new_snapshot_destination(&ctx.runtime, "vm-1", "snap-new"),
            Err(SnapshotDestinationError::Invalid(_))
        ));
    }

    #[test]
    fn parse_strict_json_rejects_duplicate_keys_and_trailing_data() {
        assert_eq!(
            parse_strict_json(br#"{"a":1,"b":[{"c":true}]}"#, "test").unwrap(),
            json!({"a": 1, "b": [{"c": true}]})
        );
        for bad in [
            r#"{"disks":[],"disks":[]}"#,
            r#"{"cpus":{"boot_vcpus":1,"boot_vcpus":2}}"#,
            r#"{"disks":[{"path":"/a","path":"/b"}]}"#,
            r#"{"serial":{"mode":"Off","mode":"Off"}}"#,
            r#"{"a":1} trailing"#,
            r#"{"a":1}{"b":2}"#,
        ] {
            assert!(
                parse_strict_json(bad.as_bytes(), "test").is_err(),
                "{bad:?} must be rejected"
            );
        }
        assert!(parse_strict_json(b"   ", "test").is_err());
    }

    #[test]
    fn marker_rejects_symlinked_ancestor_dirs_without_following() {
        let dir = real_temp_dir();
        let base = fs::canonicalize(dir.path()).unwrap();
        let real_vms = base.join("real-vms");
        let real_vm = real_vms.join("vm-1");
        fs::create_dir_all(&real_vm).unwrap();
        symlink(&real_vms, base.join("vms")).unwrap();
        let vm_dir = base.join("vms").join("vm-1");
        let marker = RestoreMarker {
            phase: RestorePhase::RestoreIntent,
            snapshot_path: "/a/b".to_string(),
            restore_options: Default::default(),
        };
        write_marker(&real_vm, &marker).unwrap();
        assert!(matches!(
            read_marker(&vm_dir),
            Err(MarkerReadError::Invalid(_))
        ));
        assert!(matches!(
            write_marker(&vm_dir, &marker),
            Err(MarkerReadError::Invalid(_))
        ));
        assert!(matches!(
            clear_marker(&vm_dir),
            Err(MarkerReadError::Invalid(_))
        ));
        assert_eq!(read_marker(&real_vm).unwrap(), Some(marker));
    }

    #[test]
    fn marker_rejects_symlinked_vm_dir_without_following() {
        let dir = real_temp_dir();
        let base = fs::canonicalize(dir.path()).unwrap();
        let vms = base.join("vms");
        let target = vms.join("target");
        fs::create_dir_all(&target).unwrap();
        symlink(&target, vms.join("vm-link")).unwrap();
        let vm_dir = vms.join("vm-link");
        let marker = RestoreMarker {
            phase: RestorePhase::RestoreIntent,
            snapshot_path: "/a/b".to_string(),
            restore_options: Default::default(),
        };
        write_marker(&target, &marker).unwrap();
        assert!(matches!(
            read_marker(&vm_dir),
            Err(MarkerReadError::Invalid(_))
        ));
        assert!(matches!(
            write_marker(&vm_dir, &marker),
            Err(MarkerReadError::Invalid(_))
        ));
        assert!(matches!(
            clear_marker(&vm_dir),
            Err(MarkerReadError::Invalid(_))
        ));
        assert_eq!(read_marker(&target).unwrap(), Some(marker));
    }

    #[test]
    fn marker_missing_vm_dir_semantics() {
        let dir = real_temp_dir();
        let vm_dir = dir.path().join("vms").join("missing");
        assert_eq!(read_marker(&vm_dir).unwrap(), None);
        clear_marker(&vm_dir).unwrap();
        let marker = RestoreMarker {
            phase: RestorePhase::RestoreIntent,
            snapshot_path: "/a/b".to_string(),
            restore_options: Default::default(),
        };
        match write_marker(&vm_dir, &marker) {
            Err(MarkerReadError::Io(error)) => {
                assert_eq!(error.kind(), io::ErrorKind::NotFound);
            }
            other => panic!("expected NotFound IO error, got {other:?}"),
        }
    }

    #[test]
    fn clear_marker_is_complete_even_if_dir_fsync_fails_after_unlink() {
        let dir = temp_vm_dir();
        let vm_dir = dir.path().join("vm");
        let marker = RestoreMarker {
            phase: RestorePhase::RestoredPaused,
            snapshot_path: "/a/b".to_string(),
            restore_options: Default::default(),
        };
        write_marker(&vm_dir, &marker).unwrap();
        FAIL_MARKER_DIR_FSYNC.with(|flag| flag.set(true));
        let result = clear_marker(&vm_dir);
        FAIL_MARKER_DIR_FSYNC.with(|flag| flag.set(false));
        assert!(result.is_ok(), "fsync failure after unlink must not error");
        assert_eq!(read_marker(&vm_dir).unwrap(), None);
    }

    #[test]
    fn inspect_confined_snapshot_accepts_valid_relative_and_absolute_paths() {
        let ctx = snapshot_ctx("vm-1");
        let canonical = fs::canonicalize(&ctx.snapshot).unwrap();
        let relative = inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").unwrap();
        assert_eq!(relative.canonical_path, canonical);
        assert_eq!(relative.config, base_persisted(&ctx.vm_dir));
        let absolute_text = canonical.to_string_lossy().into_owned();
        let absolute = inspect_confined_snapshot(&ctx.runtime, "vm-1", &absolute_text).unwrap();
        assert_eq!(absolute, relative);
        assert!(resolve_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_ok());
    }

    #[test]
    fn inspect_confined_snapshot_rejects_symlink_ancestors_and_leaf() {
        // Symlinked runtime_dir itself.
        let ctx = snapshot_ctx("vm-1");
        let base = ctx.runtime.parent().unwrap().to_path_buf();
        let runtime_link = base.join("runtime-link");
        symlink(&ctx.runtime, &runtime_link).unwrap();
        assert!(inspect_confined_snapshot(&runtime_link, "vm-1", "snap-1").is_err());

        // Symlinked vms ancestor.
        let ctx = snapshot_ctx("vm-1");
        let runtime = &ctx.runtime;
        let real_vms = runtime.join("real-vms");
        fs::rename(runtime.join("vms"), &real_vms).unwrap();
        symlink(&real_vms, runtime.join("vms")).unwrap();
        assert!(inspect_confined_snapshot(runtime, "vm-1", "snap-1").is_err());

        // Symlinked vm_id ancestor.
        let ctx = snapshot_ctx("vm-1");
        symlink(
            ctx.runtime.join("vms").join("vm-1"),
            ctx.runtime.join("vms").join("vm-2"),
        )
        .unwrap();
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-2", "snap-1").is_err());

        // Symlinked snapshots ancestor.
        let ctx = snapshot_ctx("vm-1");
        let real_snapshots = ctx.runtime.join("real-snapshots");
        fs::rename(ctx.vm_dir.join("snapshots"), &real_snapshots).unwrap();
        symlink(&real_snapshots, ctx.vm_dir.join("snapshots")).unwrap();
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_err());

        // Symlinked leaf snapshot directory.
        let ctx = snapshot_ctx("vm-1");
        symlink(
            &ctx.snapshot,
            ctx.vm_dir.join("snapshots").join("snap-link"),
        )
        .unwrap();
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-link").is_err());

        // Absolute requested path outside the snapshot root.
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", "/etc").is_err());
        let sibling = ctx.vm_dir.join("snapshots").join("snap-1");
        let outside = format!("{}-other", sibling.to_string_lossy());
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", &outside).is_err());
    }

    #[test]
    fn inspect_confined_snapshot_rejects_symlink_and_oversized_artifacts() {
        for artifact in [
            SNAPSHOT_CONFIG_FILE,
            SNAPSHOT_STATE_FILE,
            SNAPSHOT_MEMORY_RANGES_FILE,
        ] {
            let ctx = snapshot_ctx("vm-1");
            let target = ctx.runtime.join("outside-target");
            fs::write(&target, b"{}").unwrap();
            let path = ctx.snapshot.join(artifact);
            fs::remove_file(&path).unwrap();
            symlink(&target, &path).unwrap();
            assert!(
                inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_err(),
                "symlinked {artifact} must be rejected"
            );
        }

        // Oversized JSON artifacts (sparse file exceeds fstat bound).
        for artifact in [SNAPSHOT_CONFIG_FILE, SNAPSHOT_STATE_FILE] {
            let ctx = snapshot_ctx("vm-1");
            let file = File::create(ctx.snapshot.join(artifact)).unwrap();
            file.set_len(MAX_SNAPSHOT_JSON_BYTES + 1).unwrap();
            assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_err());
        }
        let ctx = snapshot_ctx("vm-1");
        let file = File::create(ctx.snapshot.join(SNAPSHOT_MEMORY_RANGES_FILE)).unwrap();
        file.set_len(MAX_SNAPSHOT_MEMORY_RANGES_BYTES + 1).unwrap();
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_err());

        // Duplicate/bad JSON in config or state.
        let ctx = snapshot_ctx("vm-1");
        fs::write(
            ctx.snapshot.join(SNAPSHOT_CONFIG_FILE),
            br#"{"cpus":{},"cpus":{}}"#,
        )
        .unwrap();
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_err());
        let ctx = snapshot_ctx("vm-1");
        fs::write(
            ctx.snapshot.join(SNAPSHOT_STATE_FILE),
            br#"{"vcpus":{},"vcpus":{}}"#,
        )
        .unwrap();
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_err());
    }

    #[test]
    fn stage_confined_snapshot_copies_privately_and_cleans_up() {
        let ctx = snapshot_ctx("vm-1");
        let original_config = fs::read(ctx.snapshot.join(SNAPSHOT_CONFIG_FILE)).unwrap();
        let original_state = fs::read(ctx.snapshot.join(SNAPSHOT_STATE_FILE)).unwrap();
        let original_memory = fs::read(ctx.snapshot.join(SNAPSHOT_MEMORY_RANGES_FILE)).unwrap();
        let staged = stage_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").unwrap();
        assert_eq!(
            staged.canonical_path,
            fs::canonicalize(&ctx.snapshot).unwrap()
        );
        assert_eq!(staged.staging_path.parent().unwrap(), ctx.vm_dir);
        let staging_name = staged
            .staging_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(staging_name.starts_with('.'));
        assert_eq!(staged.config, base_persisted(&ctx.vm_dir));
        let dir_mode = fs::symlink_metadata(&staged.staging_path)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(dir_mode & 0o077, 0, "staging dir must be private 0700");
        for name in [
            SNAPSHOT_CONFIG_FILE,
            SNAPSHOT_STATE_FILE,
            SNAPSHOT_MEMORY_RANGES_FILE,
        ] {
            let path = staged.staging_path.join(name);
            let mode = fs::symlink_metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "staged {name} must be private");
        }
        assert_eq!(
            fs::read(staged.staging_path.join(SNAPSHOT_CONFIG_FILE)).unwrap(),
            original_config
        );
        assert_eq!(
            fs::read(staged.staging_path.join(SNAPSHOT_STATE_FILE)).unwrap(),
            original_state
        );
        assert_eq!(
            fs::read(staged.staging_path.join(SNAPSHOT_MEMORY_RANGES_FILE)).unwrap(),
            original_memory
        );
        // The staging copy is independent of future source changes.
        fs::write(ctx.snapshot.join(SNAPSHOT_CONFIG_FILE), b"{}").unwrap();
        assert_eq!(
            fs::read(staged.staging_path.join(SNAPSHOT_CONFIG_FILE)).unwrap(),
            original_config
        );
        let staging_path = staged.staging_path.clone();
        staged.cleanup();
        staged.cleanup();
        assert!(!staging_path.exists());
        assert!(
            ctx.snapshot.exists(),
            "cleanup must not remove source snapshot"
        );
        drop(staged);
    }

    #[test]
    fn stage_confined_snapshot_with_fingerprints_matches_verified_directories() {
        let ctx = snapshot_ctx("vm-1");
        // Use a memory-ranges artifact large enough to span multiple staging
        // chunks so chunk-boundary hashing regressions are caught.
        let len = STAGE_COPY_CHUNK_BYTES * 2 + 123;
        let memory: Vec<u8> = (0..len).map(|index| (index % 251) as u8).collect();
        fs::write(ctx.snapshot.join(SNAPSHOT_MEMORY_RANGES_FILE), &memory).unwrap();
        let canonical = fs::canonicalize(&ctx.snapshot).unwrap();
        let staged = stage_confined_snapshot_with_fingerprints(&ctx.runtime, "vm-1", "snap-1")
            .expect("fingerprinted staging must succeed");
        assert_eq!(staged.canonical_path, canonical);
        assert_eq!(
            stage_confined_snapshot_with_fingerprints(&ctx.runtime, "vm-1", "snap-1")
                .unwrap()
                .fingerprints,
            Some(StagedSnapshotFingerprints {
                canonical: fingerprint_snapshot_dir(&ctx.snapshot).unwrap(),
                staging: fingerprint_snapshot_dir(&staged.staging_path).unwrap(),
            })
        );
        let fingerprints = staged
            .fingerprints
            .as_ref()
            .expect("fingerprinted staging must return fingerprints");
        assert_eq!(
            fingerprints.canonical,
            fingerprint_snapshot_dir(&ctx.snapshot).unwrap()
        );
        assert_eq!(
            fingerprints.staging,
            fingerprint_snapshot_dir(&staged.staging_path).unwrap()
        );
        assert_eq!(fingerprints.canonical, fingerprints.staging);
        assert_eq!(fingerprints.canonical.len(), SNAPSHOT_ARTIFACTS.len());
        for (canonical_fp, staging_fp) in fingerprints
            .canonical
            .iter()
            .zip(fingerprints.staging.iter())
        {
            assert_eq!(canonical_fp, staging_fp);
            assert_eq!(canonical_fp.sha256.len(), 64);
        }
        assert_eq!(
            staged.config,
            parse_strict_json(
                &fs::read(staged.staging_path.join(SNAPSHOT_CONFIG_FILE)).unwrap(),
                "snapshot config.json"
            )
            .unwrap()
        );

        let plain = stage_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").unwrap();
        assert!(
            plain.fingerprints.is_none(),
            "default Copy staging must stay unchanged and avoid hashing"
        );

        // A durable pin built from the fingerprinted staging result validates
        // while the canonical snapshot is unchanged and fails closed after a
        // canonical artifact mutation (the final byte is in the last chunk).
        let pin = chv_common::restore_pin::RestorePin {
            schema_version: chv_common::restore_pin::RESTORE_PIN_SCHEMA_VERSION,
            memory_restore_mode: chv_common::restore_options::MemoryRestoreMode::OnDemand,
            canonical_snapshot_path: canonical.to_string_lossy().into_owned(),
            staging_snapshot_path: Some(staged.staging_path.to_string_lossy().into_owned()),
            canonical_artifacts: fingerprints.canonical.clone(),
            staging_artifacts: fingerprints.staging.clone(),
        };
        verify_restore_pin_artifacts(&pin).expect("unmodified pin artifacts must verify");
        let memory_path = ctx.snapshot.join(SNAPSHOT_MEMORY_RANGES_FILE);
        let mut file = OpenOptions::new().write(true).open(&memory_path).unwrap();
        file.seek(SeekFrom::Start((len - 1) as u64)).unwrap();
        file.write_all(&[memory[len - 1] ^ 0xff]).unwrap();
        file.sync_all().unwrap();
        assert!(
            verify_restore_pin_artifacts(&pin).is_err(),
            "canonical artifact mutation must fail pin verification"
        );
    }

    #[test]
    fn staged_snapshot_drop_cleans_up_and_failure_leaves_no_staging() {
        let ctx = snapshot_ctx("vm-1");
        let staging_path = {
            let staged = stage_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").unwrap();
            let path = staged.staging_path.clone();
            assert!(path.exists());
            path
        };
        assert!(!staging_path.exists(), "drop must clean staging copy");

        // Bad artifact fails before/without leaving staging directories.
        let ctx = snapshot_ctx("vm-1");
        fs::write(
            ctx.snapshot.join(SNAPSHOT_CONFIG_FILE),
            br#"{"cpus":{},"cpus":{}}"#,
        )
        .unwrap();
        assert!(stage_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_err());
        let leftovers: Vec<_> = fs::read_dir(&ctx.vm_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".restore-staging-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "failed staging must leave no staging dirs: {leftovers:?}"
        );
    }

    #[test]
    fn staging_cleanup_removes_only_safe_unreferenced_directories() {
        let ctx = snapshot_ctx("vm-1");
        let staged_files = [
            SNAPSHOT_CONFIG_FILE,
            SNAPSHOT_STATE_FILE,
            SNAPSHOT_MEMORY_RANGES_FILE,
        ];
        let make_known = |name: &str| {
            let dir = ctx.vm_dir.join(name);
            fs::create_dir_all(&dir).unwrap();
            for file in staged_files {
                fs::write(dir.join(file), b"{}").unwrap();
            }
            dir
        };
        let empty = ctx.vm_dir.join(".restore-staging-empty");
        fs::create_dir_all(&empty).unwrap();
        let known = make_known(".restore-staging-known");
        let referenced_dir = make_known(".restore-staging-referenced");

        let extra = make_known(".restore-staging-extra");
        fs::write(extra.join("foreign.bin"), b"keep").unwrap();

        let external_target = ctx.runtime.join("outside-symlink-target");
        fs::create_dir_all(&external_target).unwrap();
        fs::write(external_target.join("config.json"), b"outside").unwrap();
        let symlink_dir = ctx.vm_dir.join(".restore-staging-symlink-dir");
        symlink(&external_target, &symlink_dir).unwrap();

        let symlink_artifact = make_known(".restore-staging-symlink-artifact");
        fs::remove_file(symlink_artifact.join("config.json")).unwrap();
        symlink(
            external_target.join("config.json"),
            symlink_artifact.join("config.json"),
        )
        .unwrap();

        let non_dir = ctx.vm_dir.join(".restore-staging-file");
        fs::write(&non_dir, b"not a directory").unwrap();

        let confined = ConfinedVmDir::open(&ctx.vm_dir).unwrap();
        let referenced = BTreeSet::from([".restore-staging-referenced".to_string()]);
        let removed = confined.cleanup_unreferenced_staging(&referenced).unwrap();
        assert_eq!(
            removed,
            vec![
                ".restore-staging-empty".to_string(),
                ".restore-staging-known".to_string(),
            ]
        );
        assert!(!empty.exists());
        assert!(!known.exists());
        assert!(referenced_dir.join("config.json").is_file());
        assert!(extra.join("foreign.bin").is_file());
        assert_eq!(fs::read(extra.join("config.json")).unwrap(), b"{}");
        assert!(fs::symlink_metadata(&symlink_dir)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(external_target.join("config.json").is_file());
        assert!(fs::symlink_metadata(symlink_artifact.join("config.json"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(fs::symlink_metadata(&non_dir)
            .unwrap()
            .file_type()
            .is_file());
        assert_eq!(
            fs::read(external_target.join("config.json")).unwrap(),
            b"outside"
        );
    }

    #[test]
    fn live_platform_matches_persisted_normalizes_aliases_and_rejects_drift() {
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let persisted = json!({
            "cpus": { "boot_vcpus": 1 },
            "memory": { "size": 1024 },
            "platform": {
                "kvm_hyperv": true,
                "system_uuid": uuid,
                "system_serial_number": "vm-1",
                "oem_strings": ["asset-01"],
            },
        });
        // Legacy aliases canonicalize to the same platform; kvm_hyperv is
        // ignored for comparison.
        let live = json!({
            "uuid": uuid,
            "serial_number": "vm-1",
            "smbios_oem_strings": ["asset-01"],
        });
        assert_eq!(
            validate_live_platform_matches_persisted(Some(&live), &persisted),
            Ok(())
        );
        // Absent/empty platform sections match each other.
        let plain_persisted = json!({
            "cpus": { "boot_vcpus": 1 },
            "memory": { "size": 1024 },
        });
        assert_eq!(
            validate_live_platform_matches_persisted(None, &plain_persisted),
            Ok(())
        );
        assert_eq!(
            validate_live_platform_matches_persisted(
                Some(&json!({ "kvm_hyperv": true })),
                &plain_persisted
            ),
            Ok(())
        );
        // Missing live platform vs persisted identity, and different identity,
        // both fail closed.
        assert!(validate_live_platform_matches_persisted(None, &persisted).is_err());
        let drifted = json!({
            "system_uuid": "6ba7b810-9dad-41d1-80b4-00c04fd430c8",
            "system_serial_number": "vm-1",
            "oem_strings": ["asset-01"],
        });
        assert!(validate_live_platform_matches_persisted(Some(&drifted), &persisted).is_err());
        // Malformed or unknown platform shapes fail closed.
        assert!(validate_live_platform_matches_persisted(
            Some(&json!({ "unknown_field": true })),
            &persisted
        )
        .is_err());
        assert!(validate_live_platform_matches_persisted(
            Some(&json!("not-an-object")),
            &persisted
        )
        .is_err());
        let mut malformed_persisted = persisted.clone();
        malformed_persisted["platform"]["unknown_field"] = json!(true);
        assert!(
            validate_live_platform_matches_persisted(Some(&live), &malformed_persisted).is_err()
        );
    }

    #[test]
    fn live_platform_matches_identity_requires_exact_uuid_serial_and_oem() {
        use chv_common::platform::PlatformIdentity;
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let identity = PlatformIdentity {
            uuid: uuid.to_string(),
            oem_strings: vec!["asset-01".to_string(), "rack-2".to_string()],
        };
        let live = json!({
            "system_uuid": uuid,
            "system_serial_number": "vm-1",
            "oem_strings": ["asset-01", "rack-2"],
            "kvm_hyperv": true,
        });
        assert_eq!(
            validate_live_platform_matches_identity(Some(&live), "vm-1", Some(&identity)),
            Ok(())
        );
        // Empty identity OEM strings match absent, null, or empty live lists
        // and absent aliases canonicalize.
        let no_oem = PlatformIdentity::new(uuid);
        assert_eq!(
            validate_live_platform_matches_identity(
                Some(&json!({
                    "uuid": uuid,
                    "serial_number": "vm-1",
                })),
                "vm-1",
                Some(&no_oem)
            ),
            Ok(())
        );
        assert_eq!(
            validate_live_platform_matches_identity(
                Some(&json!({
                    "system_uuid": uuid,
                    "system_serial_number": "vm-1",
                    "oem_strings": [],
                })),
                "vm-1",
                Some(&no_oem)
            ),
            Ok(())
        );
        // Wrong UUID, serial, or OEM strings fail closed.
        let mut wrong_uuid = live.clone();
        wrong_uuid["system_uuid"] = json!("6ba7b810-9dad-41d1-80b4-00c04fd430c8");
        assert!(validate_live_platform_matches_identity(
            Some(&wrong_uuid),
            "vm-1",
            Some(&identity)
        )
        .is_err());
        let mut wrong_serial = live.clone();
        wrong_serial["system_serial_number"] = json!("vm-2");
        assert!(validate_live_platform_matches_identity(
            Some(&wrong_serial),
            "vm-1",
            Some(&identity)
        )
        .is_err());
        let mut wrong_oem = live.clone();
        wrong_oem["oem_strings"] = json!(["asset-01"]);
        assert!(
            validate_live_platform_matches_identity(Some(&wrong_oem), "vm-1", Some(&identity))
                .is_err()
        );
        // None identity accepts absent/empty platform and rejects identity
        // fields.
        assert_eq!(
            validate_live_platform_matches_identity(None, "vm-1", None),
            Ok(())
        );
        assert_eq!(
            validate_live_platform_matches_identity(
                Some(&json!({ "kvm_hyperv": true })),
                "vm-1",
                None
            ),
            Ok(())
        );
        assert!(validate_live_platform_matches_identity(Some(&live), "vm-1", None).is_err());
        assert!(validate_live_platform_matches_identity(
            Some(&json!({ "system_uuid": uuid })),
            "vm-1",
            None
        )
        .is_err());
        // Malformed/unknown live platform fails closed for both identity arms.
        assert!(validate_live_platform_matches_identity(
            Some(&json!({ "mystery": true })),
            "vm-1",
            None
        )
        .is_err());
        assert!(validate_live_platform_matches_identity(
            Some(&json!({ "mystery": true })),
            "vm-1",
            Some(&identity)
        )
        .is_err());
    }

    #[test]
    fn read_vm_config_json_is_strict_and_no_follow() {
        let (_dir, vm_dir) = config_vm_fixture();
        fs::write(
            vm_dir.join("vm-config.json"),
            serde_json::to_vec(&base_persisted(&vm_dir)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_vm_config_json(&vm_dir).unwrap(),
            base_persisted(&vm_dir)
        );

        fs::write(vm_dir.join("vm-config.json"), br#"{"cpus":{},"cpus":{}}"#).unwrap();
        assert!(read_vm_config_json(&vm_dir).is_err());

        fs::write(vm_dir.join("vm-config.json"), b"[]").unwrap();
        assert!(read_vm_config_json(&vm_dir).is_err());

        let target = vm_dir.join("real-config.json");
        fs::write(
            &target,
            serde_json::to_vec(&base_persisted(&vm_dir)).unwrap(),
        )
        .unwrap();
        fs::remove_file(vm_dir.join("vm-config.json")).unwrap();
        symlink(&target, vm_dir.join("vm-config.json")).unwrap();
        assert!(read_vm_config_json(&vm_dir).is_err());

        let link_vm_dir = vm_dir.parent().unwrap().join("vm-link");
        symlink(&vm_dir, &link_vm_dir).unwrap();
        assert!(read_vm_config_json(&link_vm_dir).is_err());
    }

    #[test]
    fn full_ch_snapshot_config_normalizes_equal_to_persisted_subset() {
        let (_dir, vm_dir) = config_vm_fixture();
        let mut persisted = base_persisted(&vm_dir);
        let mut snapshot = full_ch_default_config(&vm_dir);
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(())
        );
        // Persisted legacy/default representations normalize to the same form.
        persisted["landlock"] = json!(false);
        persisted["platform"] = json!({ "kvm_hyperv": true });
        persisted["rng"] = json!({ "src": "/dev/urandom" });
        persisted["cpus"]["nested"] = json!(true);
        persisted["cpus"]["max_phys_bits"] = json!(46);
        persisted["memory"]["hotplug_method"] = json!("Acpi");
        snapshot["landlock_enable"] = json!(false);
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(())
        );
        // Console PCI defaults are stripped; serial is not a PCI device.
        snapshot["console"] = json!({
            "mode": "Off",
            "pci_segment": 0,
            "iommu": false,
            "pci_device_id": null,
        });
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(())
        );
    }

    #[test]
    fn unknown_top_level_and_nested_keys_are_rejected() {
        let (_dir, vm_dir) = config_vm_fixture();
        let persisted = base_persisted(&vm_dir);
        let snapshot = full_ch_default_config(&vm_dir);

        let mut bad_snapshot = snapshot.clone();
        bad_snapshot["extra"] = json!(true);
        assert!(
            validate_snapshot_config_against_persisted(&bad_snapshot, &persisted, &vm_dir).is_err()
        );

        let mut bad_persisted = persisted.clone();
        bad_persisted["extra"] = json!(true);
        assert!(
            validate_snapshot_config_against_persisted(&snapshot, &bad_persisted, &vm_dir).is_err()
        );

        let mut bad_snapshot = snapshot.clone();
        bad_snapshot["cpus"]["mystery"] = json!(1);
        assert!(
            validate_snapshot_config_against_persisted(&bad_snapshot, &persisted, &vm_dir).is_err()
        );

        let mut bad_snapshot = snapshot.clone();
        bad_snapshot["memory"]["mystery"] = json!(1);
        assert!(
            validate_snapshot_config_against_persisted(&bad_snapshot, &persisted, &vm_dir).is_err()
        );

        let mut bad_snapshot = snapshot.clone();
        bad_snapshot["serial"]["mystery"] = json!(1);
        assert!(
            validate_snapshot_config_against_persisted(&bad_snapshot, &persisted, &vm_dir).is_err()
        );

        let mut bad_snapshot = snapshot.clone();
        bad_snapshot["payload"]["mystery"] = json!(1);
        assert!(
            validate_snapshot_config_against_persisted(&bad_snapshot, &persisted, &vm_dir).is_err()
        );

        let mut bad_snapshot = snapshot.clone();
        bad_snapshot["cpus"]["features"]["mystery"] = json!(true);
        assert!(
            validate_snapshot_config_against_persisted(&bad_snapshot, &persisted, &vm_dir).is_err()
        );
    }

    #[test]
    fn unsupported_sections_must_be_absent_null_or_empty() {
        let (_dir, vm_dir) = config_vm_fixture();
        let mut persisted = base_persisted(&vm_dir);
        let mut snapshot = full_ch_default_config(&vm_dir);
        snapshot["fs"] = json!([]);
        snapshot["pmem"] = serde_json::Value::Null;
        persisted["nvme_absent?"] = json!(null);
        persisted.as_object_mut().unwrap().remove("nvme_absent?");
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(())
        );

        for section in [
            "rate_limit_groups",
            "generic_vhost_user",
            "fs",
            "pmem",
            "devices",
            "user_devices",
            "vdpa",
            "numa",
            "rtc",
            "pci_segments",
            "landlock_rules",
            "pvmemcontrol",
            "ivshmem",
        ] {
            let mut bad_snapshot = full_ch_default_config(&vm_dir);
            bad_snapshot[section] = json!([{ "unsupported": true }]);
            assert!(
                validate_snapshot_config_against_persisted(
                    &bad_snapshot,
                    &base_persisted(&vm_dir),
                    &vm_dir
                )
                .is_err(),
                "snapshot section {section} must be rejected"
            );
            let mut bad_persisted = base_persisted(&vm_dir);
            bad_persisted[section] = json!([{ "unsupported": true }]);
            assert!(
                validate_snapshot_config_against_persisted(
                    &full_ch_default_config(&vm_dir),
                    &bad_persisted,
                    &vm_dir
                )
                .is_err(),
                "persisted section {section} must be rejected"
            );
        }
    }

    #[test]
    fn disks_are_ordered_exact_and_attributes_are_enforced() {
        let (_dir, vm_dir) = config_vm_fixture();
        let disk_a = vm_dir.join("disk-a.img").to_string_lossy().into_owned();
        let disk_b = vm_dir.join("disk-b.img").to_string_lossy().into_owned();
        let mut persisted = base_persisted(&vm_dir);
        persisted["disks"] = json!([
            { "id": "disk-a", "path": disk_a, "readonly": true, "image_type": "Raw" },
            { "path": disk_b }
        ]);
        let mut snapshot = full_ch_default_config(&vm_dir);
        snapshot["disks"] = json!([
            {
                "id": "disk-a",
                "path": disk_a,
                "readonly": true,
                "direct": false,
                "num_queues": 1,
                "queue_size": 128,
                "vhost_user": false,
                "disable_io_uring": false,
                "disable_aio": false,
                "backing_files": false,
                "sparse": true,
                "image_type": "Raw",
                "lock_granularity": "ByteRange",
                "iommu": false,
                "pci_segment": 0,
                "serial": null,
                "vhost_socket": null
            },
            {
                "path": disk_b,
                "readonly": false,
                "direct": false,
                "num_queues": 1,
                "queue_size": 128,
                "vhost_user": false,
                "disable_io_uring": false,
                "disable_aio": false,
                "backing_files": false,
                "sparse": true,
                "image_type": "Unknown",
                "lock_granularity": "ByteRange",
                "iommu": false,
                "pci_segment": 0
            }
        ]);
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(())
        );

        let mut reordered = snapshot.clone();
        reordered["disks"] = json!([persisted["disks"][1], persisted["disks"][0]]);
        assert!(
            validate_snapshot_config_against_persisted(&reordered, &persisted, &vm_dir).is_err()
        );

        let mut duplicated = persisted.clone();
        duplicated["disks"] = json!([persisted["disks"][0], persisted["disks"][0]]);
        assert!(
            validate_snapshot_config_against_persisted(&snapshot, &duplicated, &vm_dir).is_err()
        );

        for (key, value) in [
            ("readonly", json!(false)),
            ("direct", json!(true)),
            ("num_queues", json!(2)),
            ("queue_size", json!(64)),
            ("serial", json!("disk-serial")),
            ("pci_segment", json!(1)),
            ("sparse", json!(false)),
            ("image_type", json!("Qcow2")),
            ("lock_granularity", json!("Sector")),
        ] {
            let mut changed = snapshot.clone();
            changed["disks"][0][key] = value;
            assert!(
                validate_snapshot_config_against_persisted(&changed, &persisted, &vm_dir).is_err(),
                "changing disk.{key} must be rejected"
            );
        }

        let mut changed_path = snapshot.clone();
        changed_path["disks"][0]["path"] = json!("/unauthorized/disk.img");
        assert!(
            validate_snapshot_config_against_persisted(&changed_path, &persisted, &vm_dir).is_err()
        );

        let mut unknown_key = snapshot.clone();
        unknown_key["disks"][0]["mystery"] = json!(true);
        assert!(
            validate_snapshot_config_against_persisted(&unknown_key, &persisted, &vm_dir).is_err()
        );

        let mut relative_path = snapshot.clone();
        relative_path["disks"][0]["path"] = json!("relative/disk.img");
        assert!(
            validate_snapshot_config_against_persisted(&relative_path, &persisted, &vm_dir)
                .is_err()
        );

        // Null/absent/empty disk lists normalize equal.
        let mut empty_snapshot = full_ch_default_config(&vm_dir);
        empty_snapshot["disks"] = serde_json::Value::Null;
        let mut empty_persisted = base_persisted(&vm_dir);
        empty_persisted.as_object_mut().unwrap().remove("disks");
        assert_eq!(
            validate_snapshot_config_against_persisted(&empty_snapshot, &empty_persisted, &vm_dir),
            Ok(())
        );
    }

    /// #1251: restore comparison carries the deterministic disk serial,
    /// rejects mismatched or malformed values, and keeps pre-serial persisted
    /// configs compatible (absent/null normalize equal).
    #[test]
    fn disk_serial_semantics_validate_and_compare() {
        let (_dir, vm_dir) = config_vm_fixture();
        let disk_path = vm_dir.join("disk-a.img").to_string_lossy().into_owned();
        let serial = chv_hypervisor_api::virtio_blk_serial_for_volume_id("vol-serial-a")
            .expect("safe volume id");
        let other_serial = chv_hypervisor_api::virtio_blk_serial_for_volume_id("vol-serial-b")
            .expect("safe volume id");
        assert_ne!(serial, other_serial);

        let snapshot_disk = |serial_value: serde_json::Value| {
            json!({
                "id": "disk-a",
                "path": disk_path,
                "readonly": false,
                "direct": false,
                "num_queues": 1,
                "queue_size": 128,
                "vhost_user": false,
                "disable_io_uring": false,
                "disable_aio": false,
                "backing_files": false,
                "sparse": true,
                "image_type": "Unknown",
                "lock_granularity": "ByteRange",
                "iommu": false,
                "pci_segment": 0,
                "serial": serial_value,
            })
        };
        let snapshot_for = |disk: serde_json::Value| {
            let mut snapshot = full_ch_default_config(&vm_dir);
            snapshot["disks"] = json!([disk]);
            snapshot
        };

        // Matching persisted/snapshot serial (including a full 20-byte CHV
        // serial) is accepted.
        let mut persisted = base_persisted(&vm_dir);
        persisted["disks"] = json!([{
            "id": "disk-a",
            "path": disk_path,
            "serial": serial,
        }]);
        assert_eq!(serial.len(), 20);
        assert_eq!(
            validate_snapshot_config_against_persisted(
                &snapshot_for(snapshot_disk(json!(serial))),
                &persisted,
                &vm_dir
            ),
            Ok(())
        );

        // A mismatched serial on either side fails closed.
        assert!(
            validate_snapshot_config_against_persisted(
                &snapshot_for(snapshot_disk(json!(other_serial))),
                &persisted,
                &vm_dir
            )
            .is_err(),
            "snapshot serial mismatch must be rejected"
        );
        let mut persisted_other = persisted.clone();
        persisted_other["disks"][0]["serial"] = json!(other_serial);
        assert!(
            validate_snapshot_config_against_persisted(
                &snapshot_for(snapshot_disk(json!(serial))),
                &persisted_other,
                &vm_dir
            )
            .is_err(),
            "persisted serial mismatch must be rejected"
        );

        // Pre-serial persisted configs stay compatible: absent and explicit
        // null both normalize to no serial on either side.
        let mut legacy_persisted = base_persisted(&vm_dir);
        legacy_persisted["disks"] = json!([{
            "id": "disk-a",
            "path": disk_path,
        }]);
        assert_eq!(
            validate_snapshot_config_against_persisted(
                &snapshot_for(snapshot_disk(serde_json::Value::Null)),
                &legacy_persisted,
                &vm_dir
            ),
            Ok(())
        );
        assert!(
            validate_snapshot_config_against_persisted(
                &snapshot_for(snapshot_disk(json!(serial))),
                &legacy_persisted,
                &vm_dir
            )
            .is_err(),
            "a new snapshot serial must not silently diverge from a pre-serial persisted config"
        );
        let mut snapshot_null = snapshot_for(snapshot_disk(serde_json::Value::Null));
        snapshot_null["disks"][0]
            .as_object_mut()
            .unwrap()
            .remove("serial");
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot_null, &legacy_persisted, &vm_dir),
            Ok(())
        );

        // Empty, oversized, control-byte, non-ASCII, and non-string values
        // are refused fail-closed on either side.
        for bad in [
            json!(""),
            json!("123456789012345678901"),
            json!("disk\u{0}serial"),
            json!("disk\nserial"),
            json!("disk\u{7f}serial"),
            json!("disk-é"),
            json!(123),
        ] {
            let bad_snapshot = snapshot_for(snapshot_disk(bad.clone()));
            assert!(
                validate_snapshot_config_against_persisted(
                    &bad_snapshot,
                    &legacy_persisted,
                    &vm_dir
                )
                .is_err(),
                "malformed snapshot serial {bad} must be refused"
            );
            let mut bad_persisted = legacy_persisted.clone();
            bad_persisted["disks"][0]["serial"] = bad.clone();
            assert!(
                validate_snapshot_config_against_persisted(
                    &snapshot_for(snapshot_disk(serde_json::Value::Null)),
                    &bad_persisted,
                    &vm_dir
                )
                .is_err(),
                "malformed persisted serial {bad} must be refused"
            );
        }
    }

    #[test]
    fn net_and_payload_mismatches_are_rejected() {
        let (_dir, vm_dir) = config_vm_fixture();
        let mut persisted = base_persisted(&vm_dir);
        persisted["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01" }]);
        let mut snapshot = full_ch_default_config(&vm_dir);
        snapshot["net"] = json!([{
            "tap": "tap0",
            "mac": "02:00:00:00:00:01",
            "num_queues": 2,
            "queue_size": 256,
            "vhost_user": false,
            "vhost_mode": "Client",
            "vhost_socket": null,
            "fds": null,
            "offload_tso": true,
            "offload_ufo": true,
            "offload_csum": true,
            "iommu": false,
            "pci_segment": 0
        }]);
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(())
        );

        let mut extra_nic = persisted.clone();
        extra_nic["net"] = json!([
            { "tap": "tap0", "mac": "02:00:00:00:00:01" },
            { "tap": "tap1", "mac": "02:00:00:00:00:02" }
        ]);
        assert!(
            validate_snapshot_config_against_persisted(&snapshot, &extra_nic, &vm_dir).is_err()
        );

        let mut changed = snapshot.clone();
        changed["net"][0]["mac"] = json!("02:00:00:00:00:99");
        assert!(validate_snapshot_config_against_persisted(&changed, &persisted, &vm_dir).is_err());

        let mut fds = snapshot.clone();
        fds["net"][0]["fds"] = json!([]);
        assert!(validate_snapshot_config_against_persisted(&fds, &persisted, &vm_dir).is_err());

        let mut relative_vhost = snapshot.clone();
        relative_vhost["net"][0]["vhost_socket"] = json!("relative/vhost.sock");
        assert!(
            validate_snapshot_config_against_persisted(&relative_vhost, &persisted, &vm_dir)
                .is_err()
        );

        let mut unknown_net = snapshot.clone();
        unknown_net["net"][0]["mystery"] = json!(1);
        assert!(
            validate_snapshot_config_against_persisted(&unknown_net, &persisted, &vm_dir).is_err()
        );

        // Payload mismatches and path-like cmdline rejection.
        let clean_persisted = base_persisted(&vm_dir);
        let clean_snapshot = full_ch_default_config(&vm_dir);
        let mut kernel_mismatch = clean_snapshot.clone();
        kernel_mismatch["payload"]["kernel"] = json!("/other-kernel");
        assert!(validate_snapshot_config_against_persisted(
            &kernel_mismatch,
            &clean_persisted,
            &vm_dir
        )
        .is_err());

        let mut added_firmware = clean_snapshot.clone();
        added_firmware["payload"]["firmware"] = json!("/firmware");
        assert!(validate_snapshot_config_against_persisted(
            &added_firmware,
            &clean_persisted,
            &vm_dir
        )
        .is_err());

        let mut null_payload = clean_snapshot.clone();
        null_payload["payload"]["initramfs"] = serde_json::Value::Null;
        null_payload["payload"]["cmdline"] = serde_json::Value::Null;
        assert_eq!(
            validate_snapshot_config_against_persisted(&null_payload, &clean_persisted, &vm_dir),
            Ok(())
        );

        let mut relative_cmdline_persisted = clean_persisted.clone();
        relative_cmdline_persisted["payload"]["cmdline"] = json!("./evil");
        let mut relative_cmdline_snapshot = clean_snapshot.clone();
        relative_cmdline_snapshot["payload"]["cmdline"] = json!("./evil");
        assert!(validate_snapshot_config_against_persisted(
            &relative_cmdline_snapshot,
            &relative_cmdline_persisted,
            &vm_dir
        )
        .is_err());

        let mut url_cmdline_persisted = clean_persisted.clone();
        url_cmdline_persisted["payload"]["cmdline"] = json!("file:///etc/passwd");
        let mut url_cmdline_snapshot = clean_snapshot.clone();
        url_cmdline_snapshot["payload"]["cmdline"] = json!("file:///etc/passwd");
        assert!(validate_snapshot_config_against_persisted(
            &url_cmdline_snapshot,
            &url_cmdline_persisted,
            &vm_dir
        )
        .is_err());
    }

    #[test]
    fn serial_and_console_modes_require_paths_and_match_exactly() {
        let (_dir, vm_dir) = config_vm_fixture();
        let persisted = base_persisted(&vm_dir);
        let snapshot = full_ch_default_config(&vm_dir);
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(())
        );

        // Socket missing on either side.
        let mut missing_snapshot = snapshot.clone();
        missing_snapshot["serial"] = json!({ "mode": "Socket" });
        assert!(
            validate_snapshot_config_against_persisted(&missing_snapshot, &persisted, &vm_dir)
                .is_err()
        );
        let mut missing_persisted = persisted.clone();
        missing_persisted["serial"] = json!({ "mode": "Socket" });
        assert!(
            validate_snapshot_config_against_persisted(&snapshot, &missing_persisted, &vm_dir)
                .is_err()
        );

        // Socket mismatch / relative.
        let mut mismatch = snapshot.clone();
        mismatch["serial"]["socket"] = json!(vm_dir.join("other.sock").to_string_lossy());
        assert!(
            validate_snapshot_config_against_persisted(&mismatch, &persisted, &vm_dir).is_err()
        );
        let mut relative = snapshot.clone();
        relative["serial"]["socket"] = json!("serial.sock");
        assert!(
            validate_snapshot_config_against_persisted(&relative, &persisted, &vm_dir).is_err()
        );

        // File mode missing file on either side is rejected.
        let mut file_persisted = persisted.clone();
        file_persisted["serial"] = json!({ "mode": "File" });
        let mut file_snapshot = snapshot.clone();
        file_snapshot["serial"] = json!({ "mode": "File" });
        assert!(validate_snapshot_config_against_persisted(
            &file_snapshot,
            &file_persisted,
            &vm_dir
        )
        .is_err());

        file_persisted["serial"] = json!({ "mode": "File", "file": "/var/log/serial.log" });
        file_snapshot["serial"] = json!({
            "mode": "File",
            "file": "/var/log/serial.log",
            "file_check": null
        });
        // Unknown snapshot key is still rejected even with matching file.
        assert!(validate_snapshot_config_against_persisted(
            &file_snapshot,
            &file_persisted,
            &vm_dir
        )
        .is_err());
        // Cloud Hypervisor v53 SerialConfig only flattens
        // CommonConsoleConfig; PCI fields are not part of serial config.
        for pci_field in [
            ("iommu", json!(false)),
            ("pci_segment", json!(0)),
            ("pci_device_id", json!(1)),
            ("id", json!("serial0")),
        ] {
            let mut serial_with_pci = snapshot.clone();
            serial_with_pci["serial"] = json!({
                "mode": "File",
                "file": "/var/log/serial.log",
                pci_field.0: pci_field.1
            });
            assert!(
                validate_snapshot_config_against_persisted(
                    &serial_with_pci,
                    &file_persisted,
                    &vm_dir
                )
                .is_err(),
                "serial must reject PCI field {}",
                pci_field.0
            );
        }
        let mut missing_file_snapshot = snapshot.clone();
        missing_file_snapshot["serial"] = json!({ "mode": "File" });
        assert!(validate_snapshot_config_against_persisted(
            &missing_file_snapshot,
            &file_persisted,
            &vm_dir
        )
        .is_err());

        // Console File mode missing file.
        let mut console_file_persisted = persisted.clone();
        console_file_persisted["console"] = json!({ "mode": "File" });
        let mut console_file_snapshot = snapshot.clone();
        console_file_snapshot["console"] = json!({ "mode": "File" });
        assert!(validate_snapshot_config_against_persisted(
            &console_file_snapshot,
            &console_file_persisted,
            &vm_dir
        )
        .is_err());

        // A snapshot cannot add a runtime-owned socket under vm_dir that was
        // not in the persisted config (persisted serial is Off).
        let mut serial_off_persisted = persisted.clone();
        serial_off_persisted["serial"] = json!({ "mode": "Off" });
        let mut added_socket = snapshot.clone();
        added_socket["serial"] = json!({
            "mode": "Socket",
            "socket": vm_dir.join("serial.sock").to_string_lossy()
        });
        assert!(validate_snapshot_config_against_persisted(
            &added_socket,
            &serial_off_persisted,
            &vm_dir
        )
        .is_err());

        // Console pci defaults strip, non-default iommu must match.
        let mut console_iommu = snapshot.clone();
        console_iommu["console"] = json!({ "mode": "Off", "iommu": true });
        assert!(
            validate_snapshot_config_against_persisted(&console_iommu, &persisted, &vm_dir)
                .is_err()
        );
        let mut console_iommu_persisted = persisted.clone();
        console_iommu_persisted["console"] = json!({ "mode": "Off", "iommu": true });
        assert_eq!(
            validate_snapshot_config_against_persisted(
                &console_iommu,
                &console_iommu_persisted,
                &vm_dir
            ),
            Ok(())
        );
    }

    #[test]
    fn vsock_tpm_rng_and_boolean_sections_match_strictly() {
        let (_dir, vm_dir) = config_vm_fixture();
        let vsock_socket = vm_dir.join("vsock.sock").to_string_lossy().into_owned();
        let mut persisted = base_persisted(&vm_dir);
        persisted["vsock"] = json!({ "cid": 3, "socket": vsock_socket });
        let mut snapshot = full_ch_default_config(&vm_dir);
        snapshot["vsock"] = json!({
            "cid": 3,
            "socket": vsock_socket,
            "iommu": false,
            "pci_segment": 0
        });
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(())
        );
        let mut bad_cid = snapshot.clone();
        bad_cid["vsock"]["cid"] = json!(4);
        assert!(validate_snapshot_config_against_persisted(&bad_cid, &persisted, &vm_dir).is_err());
        let mut bad_socket = snapshot.clone();
        bad_socket["vsock"]["socket"] = json!(vm_dir.join("other.sock").to_string_lossy());
        assert!(
            validate_snapshot_config_against_persisted(&bad_socket, &persisted, &vm_dir).is_err()
        );
        let mut relative_socket = snapshot.clone();
        relative_socket["vsock"]["socket"] = json!("vsock.sock");
        assert!(
            validate_snapshot_config_against_persisted(&relative_socket, &persisted, &vm_dir)
                .is_err()
        );
        let mut unknown_vsock = snapshot.clone();
        unknown_vsock["vsock"]["mystery"] = json!(true);
        assert!(
            validate_snapshot_config_against_persisted(&unknown_vsock, &persisted, &vm_dir)
                .is_err()
        );
        assert!(validate_snapshot_config_against_persisted(
            &snapshot,
            &base_persisted(&vm_dir),
            &vm_dir
        )
        .is_err());

        // TPM: persisted legacy `type` allowed/dropped, snapshot `type` rejected.
        let tpm_socket = vm_dir.join("tpm.sock").to_string_lossy().into_owned();
        let mut tpm_persisted = base_persisted(&vm_dir);
        tpm_persisted["tpm"] = json!({ "type": "Tpm2", "socket": tpm_socket });
        let mut tpm_snapshot = full_ch_default_config(&vm_dir);
        tpm_snapshot["tpm"] = json!({ "socket": tpm_socket });
        assert_eq!(
            validate_snapshot_config_against_persisted(&tpm_snapshot, &tpm_persisted, &vm_dir),
            Ok(())
        );
        let mut tpm_with_type = tpm_snapshot.clone();
        tpm_with_type["tpm"]["type"] = json!("Tpm2");
        assert!(validate_snapshot_config_against_persisted(
            &tpm_with_type,
            &tpm_persisted,
            &vm_dir
        )
        .is_err());
        let mut tpm_bad_socket = tpm_snapshot.clone();
        tpm_bad_socket["tpm"]["socket"] = json!(vm_dir.join("other-tpm.sock").to_string_lossy());
        assert!(validate_snapshot_config_against_persisted(
            &tpm_bad_socket,
            &tpm_persisted,
            &vm_dir
        )
        .is_err());

        // RNG: default source normalizes equal to absent; non-default is exact.
        let rng_persisted = base_persisted(&vm_dir);
        let mut default_rng_snapshot = full_ch_default_config(&vm_dir);
        default_rng_snapshot["rng"] = json!({ "src": "/dev/urandom", "pci_segment": 0 });
        assert_eq!(
            validate_snapshot_config_against_persisted(
                &default_rng_snapshot,
                &rng_persisted,
                &vm_dir
            ),
            Ok(())
        );
        let mut extra_rng = default_rng_snapshot.clone();
        extra_rng["rng"]["src"] = json!("/etc/urandom");
        assert!(
            validate_snapshot_config_against_persisted(&extra_rng, &rng_persisted, &vm_dir)
                .is_err()
        );
        let mut custom_rng_persisted = rng_persisted.clone();
        custom_rng_persisted["platform"] = json!({ "num_pci_segments": 3 });
        custom_rng_persisted["rng"] = json!({ "src": "/dev/random", "pci_segment": 2 });
        let mut custom_rng_snapshot = default_rng_snapshot.clone();
        custom_rng_snapshot["platform"] = json!({ "num_pci_segments": 3 });
        custom_rng_snapshot["rng"] =
            json!({ "src": "/dev/random", "pci_segment": 2, "iommu": false });
        assert_eq!(
            validate_snapshot_config_against_persisted(
                &custom_rng_snapshot,
                &custom_rng_persisted,
                &vm_dir
            ),
            Ok(())
        );
        let mut changed_pci = custom_rng_snapshot.clone();
        changed_pci["rng"]["pci_segment"] = json!(1);
        assert!(validate_snapshot_config_against_persisted(
            &changed_pci,
            &custom_rng_persisted,
            &vm_dir
        )
        .is_err());
        let mut out_of_range_rng = custom_rng_persisted.clone();
        out_of_range_rng["rng"]["pci_segment"] = json!(3);
        assert!(validate_snapshot_config_against_persisted(
            &out_of_range_rng,
            &out_of_range_rng,
            &vm_dir
        )
        .is_err());
        let mut relative_rng = default_rng_snapshot;
        relative_rng["rng"]["src"] = json!("dev/urandom");
        assert!(
            validate_snapshot_config_against_persisted(&relative_rng, &rng_persisted, &vm_dir)
                .is_err()
        );

        // Booleans default false and reject non-bools.
        let base_persisted_config = base_persisted(&vm_dir);
        let mut booleans = full_ch_default_config(&vm_dir);
        booleans["gdb"] = json!(false);
        booleans["pvpanic"] = json!(false);
        assert_eq!(
            validate_snapshot_config_against_persisted(&booleans, &base_persisted_config, &vm_dir),
            Ok(())
        );
        let mut true_watchdog = booleans.clone();
        true_watchdog["watchdog"] = json!(true);
        assert!(validate_snapshot_config_against_persisted(
            &true_watchdog,
            &base_persisted_config,
            &vm_dir
        )
        .is_err());
        let mut watchdog_persisted = base_persisted_config.clone();
        watchdog_persisted["watchdog"] = json!(true);
        assert_eq!(
            validate_snapshot_config_against_persisted(
                &true_watchdog,
                &watchdog_persisted,
                &vm_dir
            ),
            Ok(())
        );
        let mut non_bool = booleans.clone();
        non_bool["iommu"] = json!("no");
        assert!(validate_snapshot_config_against_persisted(
            &non_bool,
            &base_persisted_config,
            &vm_dir
        )
        .is_err());

        // Legacy landlock persisted key maps to landlock_enable; snapshot
        // cannot inject the legacy key.
        let mut legacy_landlock = base_persisted_config.clone();
        legacy_landlock["landlock"] = json!(true);
        let mut landlock_snapshot = full_ch_default_config(&vm_dir);
        landlock_snapshot["landlock_enable"] = json!(true);
        assert_eq!(
            validate_snapshot_config_against_persisted(
                &landlock_snapshot,
                &legacy_landlock,
                &vm_dir
            ),
            Ok(())
        );
        let mut landlock_false = landlock_snapshot.clone();
        landlock_false["landlock_enable"] = json!(false);
        assert!(validate_snapshot_config_against_persisted(
            &landlock_false,
            &legacy_landlock,
            &vm_dir
        )
        .is_err());
        let mut snapshot_legacy = full_ch_default_config(&vm_dir);
        snapshot_legacy["landlock"] = json!(true);
        assert!(validate_snapshot_config_against_persisted(
            &snapshot_legacy,
            &base_persisted_config,
            &vm_dir
        )
        .is_err());
        let mut both_legacy = base_persisted_config.clone();
        both_legacy["landlock"] = json!(false);
        both_legacy["landlock_enable"] = json!(false);
        assert!(validate_snapshot_config_against_persisted(
            &full_ch_default_config(&vm_dir),
            &both_legacy,
            &vm_dir
        )
        .is_err());

        // Platform legacy kvm_hyperv dropped on persisted only; defaults strip.
        let mut platform_persisted = base_persisted_config.clone();
        platform_persisted["platform"] = json!({ "kvm_hyperv": true });
        let mut platform_snapshot = full_ch_default_config(&vm_dir);
        platform_snapshot["platform"] = json!({
            "num_pci_segments": 1,
            "iommu_address_width_bits": 64,
            "vfio_p2p_dma": true,
            "smbios_oem_strings": [],
            "iommu_segments": []
        });
        assert_eq!(
            validate_snapshot_config_against_persisted(
                &platform_snapshot,
                &platform_persisted,
                &vm_dir
            ),
            Ok(())
        );
        let mut platform_changed = platform_snapshot;
        platform_changed["platform"]["num_pci_segments"] = json!(2);
        assert!(validate_snapshot_config_against_persisted(
            &platform_changed,
            &platform_persisted,
            &vm_dir
        )
        .is_err());
        let mut platform_changed_persisted = platform_persisted;
        platform_changed_persisted["platform"] = json!({ "num_pci_segments": 2 });
        assert_eq!(
            validate_snapshot_config_against_persisted(
                &platform_changed,
                &platform_changed_persisted,
                &vm_dir
            ),
            Ok(())
        );
        let mut snapshot_platform_kvm = full_ch_default_config(&vm_dir);
        snapshot_platform_kvm["platform"] = json!({ "kvm_hyperv": true });
        assert!(validate_snapshot_config_against_persisted(
            &snapshot_platform_kvm,
            &base_persisted(&vm_dir),
            &vm_dir
        )
        .is_err());
    }

    /// #1250: snapshot-vs-persisted comparison stays strict for the stable
    /// SMBIOS identity while accepting legacy Cloud Hypervisor key aliases.
    #[test]
    fn platform_identity_restore_comparison_accepts_aliases_and_refuses_drift() {
        let (_dir, vm_dir) = config_vm_fixture();
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let mut old_persisted = base_persisted(&vm_dir);
        let old_snapshot = full_ch_default_config(&vm_dir);
        // Pre-#1250 persisted/snapshot configs carry no platform identity and
        // must still compare equal exactly as before.
        assert!(
            old_persisted.get("platform").is_none(),
            "old persisted fixture must not have platform identity"
        );
        assert_eq!(
            validate_snapshot_config_against_persisted(&old_snapshot, &old_persisted, &vm_dir),
            Ok(())
        );

        let mut persisted = old_persisted.clone();
        persisted["platform"] = json!({
            "system_uuid": uuid,
            "system_serial_number": "vm-platform",
            "oem_strings": ["asset-01"],
            "kvm_hyperv": true,
        });
        let mut snapshot = old_snapshot.clone();
        snapshot["platform"] = json!({
            "system_uuid": uuid,
            "system_serial_number": "vm-platform",
            "oem_strings": ["asset-01"],
        });
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(()),
            "persisted legacy kvm_hyperv may coexist with the canonical identity"
        );

        // Deprecated Cloud Hypervisor aliases normalize to the same canonical
        // keys for exact comparison.
        let mut aliased_snapshot = old_snapshot.clone();
        aliased_snapshot["platform"] = json!({
            "uuid": uuid,
            "serial_number": "vm-platform",
            "smbios_oem_strings": ["asset-01"],
        });
        assert_eq!(
            validate_snapshot_config_against_persisted(&aliased_snapshot, &persisted, &vm_dir),
            Ok(()),
            "legacy aliases in a restored config must map to canonical keys"
        );

        // Multiple aliases for one canonical field are refused.
        let mut duplicate_alias = old_snapshot.clone();
        duplicate_alias["platform"] = json!({
            "system_uuid": uuid,
            "uuid": uuid,
            "system_serial_number": "vm-platform",
        });
        assert!(
            validate_snapshot_config_against_persisted(&duplicate_alias, &persisted, &vm_dir)
                .is_err()
        );

        for (label, platform) in [
            (
                "uuid drift",
                json!({
                    "system_uuid": "6ba7b810-9dad-41d1-80b4-00c04fd430c8",
                    "system_serial_number": "vm-platform",
                    "oem_strings": ["asset-01"],
                }),
            ),
            (
                "serial drift",
                json!({
                    "system_uuid": uuid,
                    "system_serial_number": "vm-other",
                    "oem_strings": ["asset-01"],
                }),
            ),
            (
                "oem drift",
                json!({
                    "system_uuid": uuid,
                    "system_serial_number": "vm-platform",
                    "oem_strings": ["asset-02"],
                }),
            ),
            ("missing identity", json!({ "kvm_hyperv": true })),
        ] {
            let mut drifted = old_snapshot.clone();
            drifted["platform"] = platform;
            assert!(
                validate_snapshot_config_against_persisted(&drifted, &persisted, &vm_dir).is_err(),
                "{label} must be refused, not normalized away"
            );
        }

        // A restored snapshot cannot introduce a kvm_hyperv key (it is only
        // tolerated in legacy persisted configs), nor inject identity into an
        // old no-identity persisted config.
        let mut snapshot_kvm = old_snapshot.clone();
        snapshot_kvm["platform"] = json!({
            "system_uuid": uuid,
            "system_serial_number": "vm-platform",
            "oem_strings": ["asset-01"],
            "kvm_hyperv": true,
        });
        assert!(
            validate_snapshot_config_against_persisted(&snapshot_kvm, &persisted, &vm_dir).is_err()
        );
        let mut fresh_identity_snapshot = old_snapshot;
        fresh_identity_snapshot["platform"] = json!({
            "system_uuid": uuid,
            "system_serial_number": "vm-platform",
        });
        assert!(validate_snapshot_config_against_persisted(
            &fresh_identity_snapshot,
            &old_persisted,
            &vm_dir
        )
        .is_err());
        old_persisted["platform"] = json!({ "kvm_hyperv": true });
        assert!(validate_snapshot_config_against_persisted(
            &fresh_identity_snapshot,
            &old_persisted,
            &vm_dir
        )
        .is_err());
    }

    #[test]
    fn debug_console_cpus_and_memory_defaults_are_strict() {
        let (_dir, vm_dir) = config_vm_fixture();
        let persisted = base_persisted(&vm_dir);
        let snapshot = full_ch_default_config(&vm_dir);
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(())
        );

        let mut default_debug = snapshot.clone();
        default_debug["debug_console"] = json!({ "mode": "Off", "iobase": 233, "file": null });
        assert_eq!(
            validate_snapshot_config_against_persisted(&default_debug, &persisted, &vm_dir),
            Ok(())
        );
        for good_debug in [
            json!({ "mode": "Off" }),
            json!({ "mode": "Off", "iobase": null }),
            json!({ "mode": "Off", "iobase": 233 }),
            json!({ "mode": "Off", "iobase": 233, "file": null }),
            serde_json::Value::Null,
        ] {
            let mut good = snapshot.clone();
            good["debug_console"] = good_debug;
            assert_eq!(
                validate_snapshot_config_against_persisted(&good, &persisted, &vm_dir),
                Ok(())
            );
        }
        for bad_debug in [
            json!({ "iobase": 233 }),
            json!({ "mode": "Off", "iobase": 1016 }),
            json!({ "mode": "Off", "iobase": 0 }),
            json!({ "mode": "Off", "iobase": 65536 }),
            json!({ "mode": "Tty" }),
            json!({ "mode": "Serial", "iobase": 233 }),
            json!({ "mode": "Off", "iobase": 233, "file": "/tmp/debug.log" }),
            json!({ "mode": "Off", "iobase": 233, "extra": 1 }),
        ] {
            let mut bad = snapshot.clone();
            bad["debug_console"] = bad_debug;
            assert!(validate_snapshot_config_against_persisted(&bad, &persisted, &vm_dir).is_err());
        }

        let mut nested_false = snapshot.clone();
        nested_false["cpus"]["nested"] = json!(false);
        assert!(
            validate_snapshot_config_against_persisted(&nested_false, &persisted, &vm_dir).is_err()
        );
        let mut missing_boot = snapshot.clone();
        missing_boot["cpus"]
            .as_object_mut()
            .unwrap()
            .remove("boot_vcpus");
        assert!(
            validate_snapshot_config_against_persisted(&missing_boot, &persisted, &vm_dir).is_err()
        );
        let mut amx = snapshot.clone();
        amx["cpus"]["features"]["amx"] = json!(true);
        assert!(validate_snapshot_config_against_persisted(&amx, &persisted, &vm_dir).is_err());
        let mut topology = snapshot.clone();
        topology["cpus"]["topology"]["cores_per_die"] = json!(2);
        assert!(
            validate_snapshot_config_against_persisted(&topology, &persisted, &vm_dir).is_err()
        );
        let mut shared = snapshot.clone();
        shared["memory"]["shared"] = json!(true);
        assert!(validate_snapshot_config_against_persisted(&shared, &persisted, &vm_dir).is_err());
        let mut thp_false = snapshot.clone();
        thp_false["memory"]["thp"] = json!(false);
        assert!(
            validate_snapshot_config_against_persisted(&thp_false, &persisted, &vm_dir).is_err()
        );
        let mut memory_optional = snapshot;
        memory_optional["memory"]["hotplug_size"] = serde_json::Value::Null;
        memory_optional["memory"]["hugepage_size"] = serde_json::Value::Null;
        assert_eq!(
            validate_snapshot_config_against_persisted(&memory_optional, &persisted, &vm_dir),
            Ok(())
        );
    }

    #[test]
    fn snapshot_compute_reservation_normalization_equality_and_fail_closed() {
        let (_dir, vm_dir) = config_vm_fixture();

        // Reserved ACPI snapshot and persisted configs with CH defaults
        // normalize to equal reservation bytes; the reservation is preserved.
        let mut persisted = base_persisted(&vm_dir);
        persisted["cpus"] = json!({ "boot_vcpus": 2, "max_vcpus": 4 });
        persisted["memory"] = json!({
            "size": 1024,
            "hotplug_method": "Acpi",
            "hotplug_size": 3072,
        });
        let mut snapshot = full_ch_default_config(&vm_dir);
        snapshot["cpus"]["boot_vcpus"] = json!(2);
        snapshot["cpus"]["max_vcpus"] = json!(4);
        snapshot["cpus"]["topology"]["cores_per_die"] = json!(4);
        snapshot["memory"]["size"] = json!(1024);
        snapshot["memory"]["hotplug_method"] = json!("Acpi");
        snapshot["memory"]["hotplug_size"] = json!(3072);
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(())
        );
        let normalized =
            normalize_config(&snapshot, ConfigSource::Snapshot, "snapshot config").unwrap();
        assert_eq!(normalized["cpus"]["boot_vcpus"], json!(2));
        assert_eq!(normalized["cpus"]["max_vcpus"], json!(4));
        assert_eq!(normalized["memory"]["hotplug_method"], json!("Acpi"));
        assert_eq!(normalized["memory"]["hotplug_size"], json!(3072));

        // Reservation mismatch in either direction fails closed; restore never
        // strips, repairs, or downgrades reserved capacity.
        let mut mismatch_cases = Vec::new();
        let mut lower_cpu_ceiling = persisted.clone();
        lower_cpu_ceiling["cpus"]["max_vcpus"] = json!(2);
        mismatch_cases.push(("persisted lost cpu ceiling", lower_cpu_ceiling));
        let mut higher_cpu_ceiling = persisted.clone();
        higher_cpu_ceiling["cpus"]["max_vcpus"] = json!(8);
        mismatch_cases.push(("persisted raised cpu ceiling", higher_cpu_ceiling));
        let mut lower_mem_ceiling = persisted.clone();
        lower_mem_ceiling["memory"]["hotplug_size"] = json!(2048);
        mismatch_cases.push(("persisted lowered memory ceiling", lower_mem_ceiling));
        let mut stripped_memory = persisted.clone();
        stripped_memory["memory"] = json!({ "size": 1024 });
        mismatch_cases.push(("persisted stripped memory reservation", stripped_memory));
        let mut stripped_cpu = persisted.clone();
        stripped_cpu["cpus"] = json!({ "boot_vcpus": 2, "max_vcpus": 2 });
        mismatch_cases.push(("persisted stripped cpu reservation", stripped_cpu));
        for (label, changed) in mismatch_cases {
            assert!(
                validate_snapshot_config_against_persisted(&snapshot, &changed, &vm_dir).is_err(),
                "{label}: snapshot/persisted mismatch must fail closed"
            );
        }

        // An unreserved snapshot cannot gain reservation fields, and a
        // reserved snapshot cannot silently match an unreserved persisted VM.
        let unreserved_persisted = base_persisted(&vm_dir);
        let unreserved_snapshot = full_ch_default_config(&vm_dir);
        assert_eq!(
            validate_snapshot_config_against_persisted(
                &unreserved_snapshot,
                &unreserved_persisted,
                &vm_dir
            ),
            Ok(())
        );
        let normalized_legacy = normalize_config(
            &unreserved_snapshot,
            ConfigSource::Snapshot,
            "snapshot config",
        )
        .unwrap();
        assert!(
            normalized_legacy["memory"].get("hotplug_method").is_none(),
            "legacy default ACPI method without hotplug_size must normalize away"
        );
        assert!(
            normalized_legacy["memory"].get("hotplug_size").is_none(),
            "legacy default ACPI memory must not gain hotplug_size"
        );
        let mut gained_cpu = unreserved_snapshot.clone();
        gained_cpu["cpus"]["boot_vcpus"] = json!(1);
        gained_cpu["cpus"]["max_vcpus"] = json!(4);
        assert!(
            validate_snapshot_config_against_persisted(&gained_cpu, &unreserved_persisted, &vm_dir)
                .is_err(),
            "unreserved snapshot cannot gain a cpu ceiling"
        );
        let mut gained_memory = unreserved_snapshot.clone();
        gained_memory["memory"]["hotplug_method"] = json!("Acpi");
        gained_memory["memory"]["hotplug_size"] = json!(1024);
        assert!(
            validate_snapshot_config_against_persisted(
                &gained_memory,
                &unreserved_persisted,
                &vm_dir
            )
            .is_err(),
            "unreserved snapshot cannot gain an ACPI memory reservation"
        );
        assert!(
            validate_snapshot_config_against_persisted(&unreserved_snapshot, &persisted, &vm_dir)
                .is_err(),
            "reserved VM cannot restore an unreserved snapshot"
        );

        // Unknown, partial, inconsistent ACPI, hotplugged_size, and
        // virtio-mem shapes fail closed during strict normalization.
        let malformed_memory = [
            (
                "virtio-mem",
                json!({
                    "size": 1024,
                    "hotplug_method": "VirtioMem",
                    "hotplug_size": 3072,
                }),
            ),
            (
                "unknown method spelling",
                json!({
                    "size": 1024,
                    "hotplug_method": "acpi",
                    "hotplug_size": 3072,
                }),
            ),
            (
                "acpi zero hotplug_size",
                json!({
                    "size": 1024,
                    "hotplug_method": "Acpi",
                    "hotplug_size": 0,
                }),
            ),
            (
                "hotplug_size without method",
                json!({ "size": 1024, "hotplug_size": 3072 }),
            ),
            (
                "hotplugged_size non-null",
                json!({
                    "size": 1024,
                    "hotplug_method": "Acpi",
                    "hotplug_size": 3072,
                    "hotplugged_size": 1024,
                }),
            ),
            (
                "unknown reservation key",
                json!({
                    "size": 1024,
                    "max_memory_bytes": 4096,
                }),
            ),
            (
                "ceiling above 1 TiB",
                json!({
                    "size": cellhv_core_types::MAX_SUPPORTED_MEMORY_BYTES,
                    "hotplug_method": "Acpi",
                    "hotplug_size": 1,
                }),
            ),
        ];
        for (label, memory) in malformed_memory {
            let mut bad_snapshot = snapshot.clone();
            bad_snapshot["memory"] = memory;
            assert!(
                validate_snapshot_config_against_persisted(&bad_snapshot, &persisted, &vm_dir)
                    .is_err(),
                "{label}: malformed snapshot memory reservation must fail closed"
            );
        }
        let mut unknown_cpu_key = snapshot.clone();
        unknown_cpu_key["cpus"]["max_cpu_ceiling"] = json!(4);
        assert!(
            validate_snapshot_config_against_persisted(&unknown_cpu_key, &persisted, &vm_dir)
                .is_err()
        );
        let mut inconsistent_topology = snapshot.clone();
        inconsistent_topology["cpus"]["topology"] = json!({
            "threads_per_core": 1,
            "cores_per_die": 2,
            "dies_per_package": 1,
            "packages": 1,
        });
        assert!(
            validate_snapshot_config_against_persisted(&inconsistent_topology, &persisted, &vm_dir)
                .is_err(),
            "topology tied to boot vCPUs rather than the reservation ceiling must fail"
        );
    }

    #[test]
    fn legacy_unreserved_default_acpi_config_without_hotplug_size_validates() {
        let (_dir, vm_dir) = config_vm_fixture();
        let mut persisted = base_persisted(&vm_dir);
        persisted["memory"]["hotplug_method"] = json!("Acpi");
        let mut snapshot = full_ch_default_config(&vm_dir);
        snapshot["memory"]["hotplug_method"] = json!("Acpi");

        for (label, candidate) in [
            ("absent hotplug_size", persisted.clone()),
            (
                "null hotplug_size",
                json!({
                    "cpus": { "boot_vcpus": 1, "max_vcpus": 1 },
                    "memory": {
                        "size": 1024,
                        "hotplug_method": "Acpi",
                        "hotplug_size": null,
                    },
                    "payload": { "kernel": "/kernel" },
                    "disks": [],
                    "net": [],
                    "serial": {
                        "mode": "Socket",
                        "socket": vm_dir.join("serial.sock").to_string_lossy(),
                    },
                    "console": { "mode": "Off" },
                }),
            ),
        ] {
            let normalized =
                normalize_config(&candidate, ConfigSource::Persisted, "persisted vm config")
                    .unwrap_or_else(|error| {
                        panic!("{label}: legacy config must normalize: {error}")
                    });
            assert!(
                normalized["memory"].get("hotplug_method").is_none(),
                "{label}: default ACPI method must normalize away"
            );
            assert!(
                normalized["memory"].get("hotplug_size").is_none(),
                "{label}: absent/null hotplug_size must stay absent"
            );
            let parsed = persisted_compute_reservation_from_config(&candidate)
                .unwrap_or_else(|error| panic!("{label}: legacy config must parse: {error}"));
            assert!(!parsed.has_reservation(), "{label}: expected unreserved");
            assert_eq!(parsed.max_memory_bytes, 1024, "{label}");
            assert_eq!(parsed.memory_hotplug_method, None, "{label}");
            let mut snapshot_candidate = snapshot.clone();
            snapshot_candidate["memory"] = candidate["memory"].clone();
            assert_eq!(
                validate_snapshot_config_against_persisted(
                    &snapshot_candidate,
                    &candidate,
                    &vm_dir
                ),
                Ok(()),
                "{label}: legacy persisted + snapshot configs must validate"
            );
        }
    }

    #[test]
    fn persisted_compute_reservation_matches_durable_definition_strictly() {
        let mut config = json!({
            "cpus": { "boot_vcpus": 2, "max_vcpus": 4 },
            "memory": {
                "size": 1024,
                "hotplug_method": "Acpi",
                "hotplug_size": 3072,
            },
        });
        let reserved = cellhv_core_types::ComputeSpec::new_with_reservation(
            2,
            1024,
            None,
            None,
            Some(4),
            Some(4096),
            Some(cellhv_core_types::MemoryHotplugMethod::Acpi),
        )
        .unwrap();
        validate_persisted_compute_reservation_matches_definition(&config, &reserved).unwrap();

        // Different current values or ceilings fail with the stable mismatch
        // code; never repair or strip the persisted config.
        let unreserved = cellhv_core_types::ComputeSpec::new(2, 1024).unwrap();
        let error = validate_persisted_compute_reservation_matches_definition(&config, &unreserved)
            .expect_err("reserved config must not match an unreserved definition");
        assert!(
            error.contains(cellhv_core_types::COMPUTE_RESERVATION_CONFIG_MISMATCH),
            "expected stable mismatch code, got: {error}"
        );

        config["cpus"]["max_vcpus"] = json!(8);
        let error = validate_persisted_compute_reservation_matches_definition(&config, &reserved)
            .expect_err("altered ceiling must fail");
        assert!(
            error.contains(cellhv_core_types::COMPUTE_RESERVATION_CONFIG_MISMATCH),
            "expected stable mismatch code, got: {error}"
        );

        let unreserved_config = json!({
            "cpus": { "boot_vcpus": 2, "max_vcpus": 2 },
            "memory": { "size": 1024 },
        });
        let error = validate_persisted_compute_reservation_matches_definition(
            &unreserved_config,
            &cellhv_core_types::ComputeSpec::new_with_reservation(
                2,
                1024,
                None,
                None,
                Some(4),
                Some(4096),
                Some(cellhv_core_types::MemoryHotplugMethod::Acpi),
            )
            .unwrap(),
        )
        .expect_err("unreserved config cannot satisfy a reserved definition");
        assert!(
            error.contains(cellhv_core_types::COMPUTE_RESERVATION_CONFIG_MISMATCH),
            "expected stable mismatch code, got: {error}"
        );
        validate_persisted_compute_reservation_matches_definition(&unreserved_config, &unreserved)
            .unwrap();

        // Cloud Hypervisor's default/legacy unreserved serialization carries
        // `hotplug_method: "Acpi"` without `hotplug_size`; it matches an
        // unreserved durable definition but never a reserved one.
        let legacy_unreserved_config = json!({
            "cpus": { "boot_vcpus": 2, "max_vcpus": 2 },
            "memory": { "size": 1024, "hotplug_method": "Acpi" },
        });
        validate_persisted_compute_reservation_matches_definition(
            &legacy_unreserved_config,
            &unreserved,
        )
        .unwrap();
        let error = validate_persisted_compute_reservation_matches_definition(
            &legacy_unreserved_config,
            &cellhv_core_types::ComputeSpec::new_with_reservation(
                2,
                1024,
                None,
                None,
                Some(4),
                Some(4096),
                Some(cellhv_core_types::MemoryHotplugMethod::Acpi),
            )
            .unwrap(),
        )
        .expect_err("legacy default ACPI config cannot satisfy a reserved definition");
        assert!(
            error.contains(cellhv_core_types::COMPUTE_RESERVATION_CONFIG_MISMATCH),
            "expected stable mismatch code, got: {error}"
        );
    }

    #[test]
    fn snapshot_memory_ranges_bound_includes_reserved_region_and_clamps_safely() {
        assert_eq!(
            snapshot_memory_ranges_max_bytes(
                br#"{"memory":{"size":1024,"hotplug_method":"Acpi","hotplug_size":3072}}"#
            )
            .unwrap(),
            MAX_SNAPSHOT_MEMORY_RANGES_BYTES,
            "small reserved configs keep the reviewed minimum bound"
        );
        assert_eq!(
            snapshot_memory_ranges_max_bytes(
                br#"{"memory":{"size":1073741824,"hotplug_method":"Acpi","hotplug_size":1073741824}}"#
            )
            .unwrap(),
            2 * 1024 * 1024 * 1024
        );
        // An untrusted reserved ceiling above 1 TiB clamps to the reviewed
        // absolute memory-ranges bound rather than under- or over-flowing.
        let oversized_reserved = format!(
            r#"{{"memory":{{"size":{},"hotplug_method":"Acpi","hotplug_size":{}}}}}"#,
            cellhv_core_types::MAX_SUPPORTED_MEMORY_BYTES,
            cellhv_core_types::MAX_SUPPORTED_MEMORY_BYTES
        );
        assert_eq!(
            snapshot_memory_ranges_max_bytes(oversized_reserved.as_bytes()).unwrap(),
            MAX_SNAPSHOT_MEMORY_RANGES_ABSOLUTE_BYTES
        );
        assert!(snapshot_memory_ranges_max_bytes(
            br#"{"memory":{"size":18446744073709551615,"hotplug_method":"Acpi","hotplug_size":1}}"#
        )
        .is_err());

        // Artifact inspection accepts the full reserved region (size +
        // hotplug_size) and rejects one page beyond it.
        let ctx = snapshot_ctx("vm-1");
        let config_path = ctx.snapshot.join(SNAPSHOT_CONFIG_FILE);
        let mut config: serde_json::Value =
            serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
        let two_gib = 2u64 * 1024 * 1024 * 1024;
        config["cpus"] = json!({ "boot_vcpus": 2, "max_vcpus": 4 });
        config["memory"] = json!({
            "size": two_gib,
            "hotplug_method": "Acpi",
            "hotplug_size": two_gib,
        });
        fs::write(&config_path, serde_json::to_vec(&config).unwrap()).unwrap();
        let memory = File::create(ctx.snapshot.join(SNAPSHOT_MEMORY_RANGES_FILE)).unwrap();
        memory.set_len(2 * two_gib).unwrap();
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_ok());
        memory.set_len(2 * two_gib + 1).unwrap();
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_err());
    }

    #[test]
    fn symlinked_child_components_and_leaves_under_vm_dir_are_rejected() {
        // Symlinked child directory under vm_dir pointing outside.
        let (dir, vm_dir) = config_vm_fixture();
        let base = fs::canonicalize(dir.path()).unwrap();
        let outside = base.join("outside");
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, vm_dir.join("linkdir")).unwrap();
        let socket_path = vm_dir.join("linkdir").join("serial.sock");
        let mut persisted = base_persisted(&vm_dir);
        persisted["serial"] = json!({ "mode": "Socket", "socket": socket_path });
        let mut snapshot = full_ch_default_config(&vm_dir);
        snapshot["serial"] = json!({ "mode": "Socket", "socket": socket_path });
        assert!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir).is_err(),
            "symlinked child dir under vm_dir must be rejected"
        );

        // Symlinked child pointing to another VM runtime dir.
        let (_dir2, vm_dir2) = config_vm_fixture();
        let base2 = fs::canonicalize(_dir2.path()).unwrap();
        let other_vm = base2.join("runtime").join("vms").join("vm-2");
        fs::create_dir_all(&other_vm).unwrap();
        symlink(&other_vm, vm_dir2.join("shared")).unwrap();
        let other_socket = vm_dir2.join("shared").join("serial.sock");
        let mut persisted2 = base_persisted(&vm_dir2);
        persisted2["serial"] = json!({ "mode": "Socket", "socket": other_socket });
        let mut snapshot2 = full_ch_default_config(&vm_dir2);
        snapshot2["serial"] = json!({ "mode": "Socket", "socket": other_socket });
        assert!(
            validate_snapshot_config_against_persisted(&snapshot2, &persisted2, &vm_dir2).is_err(),
            "symlinked child pointing at another vm dir must be rejected"
        );

        // Symlinked leaf file under vm_dir.
        let (_dir3, vm_dir3) = config_vm_fixture();
        let target = vm_dir3.join("real-serial.sock");
        fs::write(&target, b"").unwrap();
        symlink(&target, vm_dir3.join("serial.sock")).unwrap();
        let persisted3 = base_persisted(&vm_dir3);
        let snapshot3 = full_ch_default_config(&vm_dir3);
        assert!(
            validate_snapshot_config_against_persisted(&snapshot3, &persisted3, &vm_dir3).is_err(),
            "symlinked leaf under vm_dir must be rejected"
        );
    }

    #[test]
    fn malformed_paths_and_symlinked_vm_dir_ancestor_are_rejected() {
        let (_dir, vm_dir) = config_vm_fixture();
        let persisted = base_persisted(&vm_dir);
        let snapshot = full_ch_default_config(&vm_dir);

        for bad_path in [
            format!("{}/../escape", vm_dir.display()),
            format!("{}//double", vm_dir.display()),
            format!("{}/./dot", vm_dir.display()),
            format!("{}/back\\slash", vm_dir.display()),
            format!("{}/trailing/", vm_dir.display()),
            format!("{}/nul\0byte", vm_dir.display()),
            format!("{}/{}", vm_dir.display(), "a".repeat(4096)),
            "relative/path".to_string(),
        ] {
            let mut bad_persisted = persisted.clone();
            bad_persisted["disks"] = json!([{ "path": bad_path }]);
            let mut bad_snapshot = snapshot.clone();
            bad_snapshot["disks"] = json!([{ "path": bad_path }]);
            assert!(
                validate_snapshot_config_against_persisted(&bad_snapshot, &bad_persisted, &vm_dir)
                    .is_err(),
                "bad path {bad_path:?} must be rejected"
            );
        }

        // A vm_dir reached through a symlinked ancestor must fail closed.
        let dir = real_temp_dir();
        let base = fs::canonicalize(dir.path()).unwrap();
        let real_root = base.join("real-root");
        let vm_dir_real = real_root.join("vms").join("vm-1");
        fs::create_dir_all(&vm_dir_real).unwrap();
        let link_root = base.join("link-root");
        symlink(&real_root, &link_root).unwrap();
        let vm_dir_link = link_root.join("vms").join("vm-1");
        let persisted = base_persisted(&vm_dir_real);
        let snapshot = full_ch_default_config(&vm_dir_real);
        assert!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir_link)
                .is_err(),
            "symlinked vm_dir ancestor must be rejected"
        );
    }

    fn assert_schema_patch(
        vm_dir: &Path,
        name: &str,
        expect_ok: bool,
        patch: &dyn Fn(&mut serde_json::Value),
    ) {
        let mut persisted = base_persisted(vm_dir);
        let mut snapshot = full_ch_default_config(vm_dir);
        patch(&mut persisted);
        patch(&mut snapshot);
        let result = validate_snapshot_config_against_persisted(&snapshot, &persisted, vm_dir);
        assert_eq!(result.is_ok(), expect_ok, "{name}: result={result:?}");
    }

    #[test]
    fn ch_v53_schema_types_ranges_and_cross_field_checks_are_enforced() {
        let (_dir, vm_dir) = config_vm_fixture();
        let check = |name: &str, expect_ok: bool, patch: &dyn Fn(&mut serde_json::Value)| {
            assert_schema_patch(&vm_dir, name, expect_ok, patch);
        };

        // CPUs: u32 boot/max, CH v53 max cap, topology u16 and cross-field
        // constraints, plus typed affinity/max_phys_bits fields.
        check("cpu boot exceeds max", false, &|v| {
            v["cpus"]["boot_vcpus"] = json!(2);
            v["cpus"]["max_vcpus"] = json!(1);
        });
        check("cpu max exceeds 8192 cap", false, &|v| {
            v["cpus"]["max_vcpus"] = json!(8193);
        });
        check("cpu max 8192 with topology", true, &|v| {
            v["cpus"]["max_vcpus"] = json!(8192);
            v["cpus"]["topology"] = json!({
                "threads_per_core": 1,
                "cores_per_die": 8192,
                "dies_per_package": 1,
                "packages": 1
            });
        });
        check("cpu boot/max u32 overflow", false, &|v| {
            v["cpus"]["boot_vcpus"] = json!(4_294_967_296u64);
            v["cpus"]["max_vcpus"] = json!(4_294_967_296u64);
        });
        check("cpu topology zero part", false, &|v| {
            v["cpus"]["topology"]["cores_per_die"] = json!(0);
        });
        check("cpu topology u16 overflow", false, &|v| {
            v["cpus"]["topology"]["threads_per_core"] = json!(65536);
        });
        check("cpu topology product mismatch", false, &|v| {
            v["cpus"]["max_vcpus"] = json!(2);
        });
        #[cfg(target_arch = "x86_64")]
        check("cpu x86 threads_per_core > 2", false, &|v| {
            v["cpus"]["topology"]["threads_per_core"] = json!(3);
            v["cpus"]["topology"]["cores_per_die"] = json!(1);
            v["cpus"]["max_vcpus"] = json!(3);
            v["cpus"]["boot_vcpus"] = json!(1);
        });
        check("cpu max_phys_bits u8 overflow", false, &|v| {
            v["cpus"]["max_phys_bits"] = json!(256);
        });
        check("cpu affinity vcpu u32 overflow", false, &|v| {
            v["cpus"]["affinity"] = json!([{ "vcpu": 4_294_967_296u64, "host_cpus": [0] }]);
        });
        check("cpu affinity negative host cpu", false, &|v| {
            v["cpus"]["affinity"] = json!([{ "vcpu": 0, "host_cpus": [-1] }]);
        });
        check("cpu affinity valid", true, &|v| {
            v["cpus"]["affinity"] = json!([{ "vcpu": 0, "host_cpus": [0, 1, 3] }]);
        });

        // Memory: singular hugepage_size, hugepages dependency, power-of-two,
        // shared/mergeable exclusivity, typed fields.
        check("memory plural hugepages_size key", false, &|v| {
            v["memory"]["hugepages_size"] = json!(2_097_152);
        });
        check("memory hugepage_size without hugepages", false, &|v| {
            v["memory"]["hugepage_size"] = json!(2_097_152);
        });
        check("memory hugepage_size not power of two", false, &|v| {
            v["memory"]["hugepages"] = json!(true);
            v["memory"]["hugepage_size"] = json!(3_145_728);
        });
        check("memory hugepages with valid hugepage_size", true, &|v| {
            v["memory"]["size"] = json!(4_194_304);
            v["memory"]["hugepages"] = json!(true);
            v["memory"]["hugepage_size"] = json!(2_097_152);
        });
        check(
            "memory hugepages with valid 1GiB hugepage_size",
            true,
            &|v| {
                v["memory"]["size"] = json!(4_294_967_296u64);
                v["memory"]["hugepages"] = json!(true);
                v["memory"]["hugepage_size"] = json!(1_073_741_824u64);
            },
        );
        check("memory hugepages misaligned memory size", false, &|v| {
            v["memory"]["size"] = json!(3_145_728);
            v["memory"]["hugepages"] = json!(true);
            v["memory"]["hugepage_size"] = json!(2_097_152);
        });
        check("memory hugepages unsupported hugepage_size", false, &|v| {
            v["memory"]["size"] = json!(33_554_432);
            v["memory"]["hugepages"] = json!(true);
            v["memory"]["hugepage_size"] = json!(4_194_304);
        });
        check("memory shared and mergeable", false, &|v| {
            v["memory"]["shared"] = json!(true);
            v["memory"]["mergeable"] = json!(true);
        });
        check("memory invalid hotplug_method", false, &|v| {
            v["memory"]["hotplug_method"] = json!("Bogus");
        });
        check("memory negative size", false, &|v| {
            v["memory"]["size"] = json!(-1);
        });

        // Payload: exactly one boot item; firmware + cmdline/initramfs is
        // rejected fail-closed instead of accepting CH's cleared mutation.
        check("payload firmware alone", true, &|v| {
            v["payload"] = json!({ "firmware": "/firmware" });
        });
        check("payload firmware plus cmdline", false, &|v| {
            v["payload"] = json!({ "firmware": "/firmware", "cmdline": "console=ttyS0" });
        });
        check("payload firmware plus initramfs", false, &|v| {
            v["payload"] = json!({ "firmware": "/firmware", "initramfs": "/initrd" });
        });
        check("payload firmware and kernel", false, &|v| {
            v["payload"] = json!({ "firmware": "/firmware", "kernel": "/kernel" });
        });
        check("payload missing boot item", false, &|v| {
            v["payload"] = json!({});
        });
        check("payload null", false, &|v| {
            v["payload"] = serde_json::Value::Null;
        });
        check("payload kernel with cmdline and initramfs", true, &|v| {
            v["payload"]["cmdline"] = json!("console=ttyS0");
            v["payload"]["initramfs"] = json!("/initrd");
        });

        // Platform: segment bounds, iommu segment range, address width, fd
        // dependency, and boolean typing.
        check("platform zero pci segments", false, &|v| {
            v["platform"] = json!({ "num_pci_segments": 0 });
        });
        check("platform too many pci segments", false, &|v| {
            v["platform"] = json!({ "num_pci_segments": 97 });
        });
        check("platform 96 pci segments", true, &|v| {
            v["platform"] = json!({ "num_pci_segments": 96 });
        });
        check("platform iommu segment out of range", false, &|v| {
            v["platform"] = json!({ "num_pci_segments": 2, "iommu_segments": [2] });
        });
        check("platform iommu segment valid", true, &|v| {
            v["platform"] = json!({ "num_pci_segments": 2, "iommu_segments": [1] });
        });
        check("platform iommu width > 64", false, &|v| {
            v["platform"] = json!({ "iommu_address_width_bits": 65 });
        });
        check("platform iommu width u8 overflow", false, &|v| {
            v["platform"] = json!({ "iommu_address_width_bits": 256 });
        });
        check("platform iommufd_fd without iommufd", false, &|v| {
            v["platform"] = json!({ "iommufd_fd": 5 });
        });
        check("platform iommufd_fd with iommufd", true, &|v| {
            v["platform"] = json!({ "iommufd": true, "iommufd_fd": 5 });
        });
        check("platform iommufd_fd i32 overflow", false, &|v| {
            v["platform"] = json!({ "iommufd": true, "iommufd_fd": 2_147_483_648u64 });
        });
        check("platform vfio_p2p_dma non-bool", false, &|v| {
            v["platform"] = json!({ "vfio_p2p_dma": "yes" });
        });
        check("platform tdx non-bool", false, &|v| {
            v["platform"] = json!({ "tdx": 1 });
        });
        check("platform sev_snp non-bool", false, &|v| {
            v["platform"] = json!({ "sev_snp": "yes" });
        });
        check(
            "platform iommu segment 0 rejects default rng/console",
            false,
            &|v| {
                v["platform"] = json!({ "iommu_segments": [0] });
            },
        );

        // Console and RNG PCI common validation.
        check("console pci_device_id 0", false, &|v| {
            v["console"] = json!({ "mode": "Off", "pci_device_id": 0 });
        });
        check("console pci_device_id 32", false, &|v| {
            v["console"] = json!({ "mode": "Off", "pci_device_id": 32 });
        });
        check("console pci_segment out of range", false, &|v| {
            v["console"] = json!({ "mode": "Off", "pci_segment": 1 });
        });
        check("console iommu segment without iommu", false, &|v| {
            v["platform"] = json!({ "num_pci_segments": 2, "iommu_segments": [1] });
            v["console"] = json!({ "mode": "Off", "pci_segment": 1 });
        });
        check("console iommu segment with iommu", true, &|v| {
            v["platform"] = json!({ "num_pci_segments": 2, "iommu_segments": [1] });
            v["console"] = json!({ "mode": "Off", "pci_segment": 1, "iommu": true });
        });
        check("rng pci_device_id 0", false, &|v| {
            v["rng"] = json!({ "src": "/dev/urandom", "pci_device_id": 0 });
        });
        check("rng missing src", false, &|v| {
            v["rng"] = json!({ "pci_segment": 0 });
        });
    }

    #[test]
    fn vsock_cid_and_pci_checks_match_ch_v53() {
        let (_dir, vm_dir) = config_vm_fixture();
        let socket = vm_dir.join("vsock.sock").to_string_lossy().into_owned();
        let check = |name: &str, expect_ok: bool, patch: &dyn Fn(&mut serde_json::Value)| {
            let _ = &socket;
            assert_schema_patch(&vm_dir, name, expect_ok, patch);
        };
        check("vsock cid 3 valid", true, &|v| {
            v["vsock"] = json!({ "cid": 3, "socket": socket });
        });
        for cid in [0u32, 1, 2, u32::MAX] {
            check(&format!("vsock reserved cid {cid}"), false, &|v| {
                v["vsock"] = json!({ "cid": cid, "socket": socket });
            });
        }
        check("vsock cid u32 overflow", false, &|v| {
            v["vsock"] = json!({ "cid": 4_294_967_296u64, "socket": socket });
        });
        check("vsock missing socket", false, &|v| {
            v["vsock"] = json!({ "cid": 3 });
        });
        check("vsock null socket", false, &|v| {
            v["vsock"] = json!({ "cid": 3, "socket": null });
        });
        check("vsock pci_device_id 0", false, &|v| {
            v["vsock"] = json!({ "cid": 3, "socket": socket, "pci_device_id": 0 });
        });
        check("vsock pci_segment out of range", false, &|v| {
            v["vsock"] = json!({ "cid": 3, "socket": socket, "pci_segment": 1 });
        });
    }

    #[test]
    fn disk_schema_and_cross_field_checks_match_ch_v53() {
        let (_dir, vm_dir) = config_vm_fixture();
        let check = |name: &str, expect_ok: bool, patch: &dyn Fn(&mut serde_json::Value)| {
            assert_schema_patch(&vm_dir, name, expect_ok, patch);
        };

        check("disk path baseline", true, &|v| {
            v["disks"] = json!([{ "path": "/disk.img" }]);
        });
        check("disk path and vhost socket", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "vhost_socket": "/vhost.sock" }]);
        });
        check("disk path with null vhost socket", true, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "vhost_socket": null }]);
        });
        check("disk missing path", false, &|v| {
            v["disks"] = json!([{}]);
        });
        check("disk vhost socket without vhost_user", false, &|v| {
            v["disks"] = json!([{ "vhost_socket": "/vhost.sock" }]);
        });
        check("disk vhost_user missing socket", false, &|v| {
            v["memory"]["shared"] = json!(true);
            v["disks"] = json!([{ "vhost_user": true }]);
        });
        check("disk vhost_user with path and socket", false, &|v| {
            v["memory"]["shared"] = json!(true);
            v["disks"] = json!([{
                "path": "/disk.img",
                "vhost_user": true,
                "vhost_socket": "/vhost.sock"
            }]);
        });
        check("disk vhost_user requires shared memory", false, &|v| {
            v["disks"] = json!([{
                "vhost_user": true,
                "vhost_socket": "/vhost.sock"
            }]);
        });
        check("disk vhost_user with shared memory", true, &|v| {
            v["memory"]["shared"] = json!(true);
            v["disks"] = json!([{
                "vhost_user": true,
                "vhost_socket": "/vhost.sock"
            }]);
        });
        check("disk vhost_user with hugepage memory", true, &|v| {
            v["memory"]["hugepages"] = json!(true);
            v["disks"] = json!([{
                "vhost_user": true,
                "vhost_socket": "/vhost.sock"
            }]);
        });
        check("disk vhost_user rejects iommu", false, &|v| {
            v["memory"]["shared"] = json!(true);
            v["disks"] = json!([{
                "vhost_user": true,
                "vhost_socket": "/vhost.sock",
                "iommu": true
            }]);
        });
        check(
            "disk vhost_user rejects rate limiter presence",
            false,
            &|v| {
                v["memory"]["shared"] = json!(true);
                v["disks"] = json!([{
                    "vhost_user": true,
                    "vhost_socket": "/vhost.sock",
                    "rate_limiter_config": {}
                }]);
            },
        );
        check("disk vhost_user allows null rate limiter", true, &|v| {
            v["memory"]["shared"] = json!(true);
            v["disks"] = json!([{
                "vhost_user": true,
                "vhost_socket": "/vhost.sock",
                "rate_limiter_config": null
            }]);
        });
        check("disk non-vhost rate_limit_group unsupported", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "rate_limit_group": "group0" }]);
        });
        check("disk num_queues exceeds boot_vcpus", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "num_queues": 2 }]);
        });
        check("disk non-power-of-two queue_size", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "queue_size": 3 }]);
        });
        check("disk zero queue_size", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "queue_size": 0 }]);
        });
        check("disk minimum block queue_size", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "queue_size": 2 }]);
        });
        check("disk queue_size u16 overflow", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "queue_size": 65536 }]);
        });
        check("disk valid queue_size", true, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "queue_size": 4 }]);
        });
        check("disk serial 20 bytes", true, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "serial": "12345678901234567890" }]);
        });
        check("disk serial 21 bytes", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "serial": "123456789012345678901" }]);
        });
        check("disk serial empty", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "serial": "" }]);
        });
        check("disk serial control byte", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "serial": "disk\nserial" }]);
        });
        check("disk serial non-ascii", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "serial": "disk-é" }]);
        });
        check("disk invalid image_type", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "image_type": "Bogus" }]);
        });
        check("disk FixedVhd image_type", true, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "image_type": "FixedVhd" }]);
        });
        check("disk invalid lock_granularity", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "lock_granularity": "Sector" }]);
        });
        check("disk Full lock_granularity", true, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "lock_granularity": "Full" }]);
        });
        check("disk pci_device_id 0", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "pci_device_id": 0 }]);
        });
        check("disk pci_device_id 32", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "pci_device_id": 32 }]);
        });
        check("disk pci_device_id 31", true, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "pci_device_id": 31 }]);
        });
        check("disk pci segment out of range", false, &|v| {
            v["disks"] = json!([{ "path": "/disk.img", "pci_segment": 1 }]);
        });
        check("disk pci segment valid on second segment", true, &|v| {
            v["platform"] = json!({ "num_pci_segments": 2 });
            v["disks"] = json!([{ "path": "/disk.img", "pci_segment": 1 }]);
        });
        check("disk iommu segment without iommu", false, &|v| {
            v["platform"] = json!({ "num_pci_segments": 2, "iommu_segments": [1] });
            v["disks"] = json!([{ "path": "/disk.img", "pci_segment": 1 }]);
        });
        check("disk iommu segment with iommu", true, &|v| {
            v["platform"] = json!({ "num_pci_segments": 2, "iommu_segments": [1] });
            v["disks"] = json!([{ "path": "/disk.img", "pci_segment": 1, "iommu": true }]);
        });
        check(
            "disk queue_affinity queue_index u16 overflow",
            false,
            &|v| {
                v["disks"] = json!([{
                    "path": "/disk.img",
                    "queue_affinity": [{ "queue_index": 65536, "host_cpus": [0] }]
                }]);
            },
        );
        check("disk queue_affinity valid", true, &|v| {
            v["disks"] = json!([{
                "path": "/disk.img",
                "queue_affinity": [{ "queue_index": 0, "host_cpus": [0] }]
            }]);
        });
        check("disk token bucket missing refill_time", false, &|v| {
            v["disks"] = json!([{
                "path": "/disk.img",
                "rate_limiter_config": { "bandwidth": { "size": 1 } }
            }]);
        });
        check("disk valid rate limiter", true, &|v| {
            v["disks"] = json!([{
                "path": "/disk.img",
                "rate_limiter_config": {
                    "bandwidth": { "size": 1, "one_time_burst": null, "refill_time": 1 }
                }
            }]);
        });
    }

    #[test]
    fn net_schema_and_cross_field_checks_match_ch_v53() {
        let (_dir, vm_dir) = config_vm_fixture();
        let check = |name: &str, expect_ok: bool, patch: &dyn Fn(&mut serde_json::Value)| {
            assert_schema_patch(&vm_dir, name, expect_ok, patch);
        };
        let nic = || json!({ "tap": "tap0", "mac": "02:00:00:00:00:01" });

        check("net baseline", true, &|v| {
            v["net"] = json!([nic()]);
        });
        check("net non-null empty fds rejected", false, &|v| {
            v["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "fds": [] }]);
        });
        check("net non-null fds rejected", false, &|v| {
            v["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "fds": [3, 4] }]);
        });
        check("net null fds accepted", true, &|v| {
            v["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "fds": null }]);
        });
        check("net num_queues below 2", false, &|v| {
            v["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "num_queues": 1 }]);
        });
        check("net num_queues/2 exceeds boot_vcpus", false, &|v| {
            v["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "num_queues": 4 }]);
        });
        check("net queue_size non-power-of-two", false, &|v| {
            v["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "queue_size": 3 }]);
        });
        check("net queue_size zero", false, &|v| {
            v["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "queue_size": 0 }]);
        });
        check("net queue_size u16 overflow", false, &|v| {
            v["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "queue_size": 65536 }]);
        });
        check("net queue_size valid", true, &|v| {
            v["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "queue_size": 4 }]);
        });
        check("net mtu too small", false, &|v| {
            v["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "mtu": 1279 }]);
        });
        check("net mtu minimum", true, &|v| {
            v["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "mtu": 1280 }]);
        });
        check("net mtu u16 overflow", false, &|v| {
            v["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "mtu": 65536 }]);
        });
        check("net csum off with tso/ufo on", false, &|v| {
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "offload_csum": false
            }]);
        });
        check("net all offloads disabled", true, &|v| {
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "offload_csum": false,
                "offload_tso": false,
                "offload_ufo": false
            }]);
        });
        check("net ip without mask", false, &|v| {
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "ip": "192.168.1.10"
            }]);
        });
        check("net mask without ip", false, &|v| {
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "mask": "255.255.255.0"
            }]);
        });
        check("net ip and mask valid", true, &|v| {
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "ip": "192.168.1.10",
                "mask": "255.255.255.0"
            }]);
        });
        check("net malformed ip", false, &|v| {
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "ip": "192.168.1.999",
                "mask": "255.255.255.0"
            }]);
        });
        check("net invalid vhost_mode", false, &|v| {
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "vhost_mode": "Peer"
            }]);
        });
        check("net vhost_mode Server", true, &|v| {
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "vhost_mode": "Server"
            }]);
        });
        check("net vhost_user missing socket", false, &|v| {
            v["memory"]["shared"] = json!(true);
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "vhost_user": true
            }]);
        });
        check("net vhost_user requires shared memory", false, &|v| {
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "vhost_user": true,
                "vhost_socket": "/vhost.sock"
            }]);
        });
        check("net vhost_user with shared memory", true, &|v| {
            v["memory"]["shared"] = json!(true);
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "vhost_user": true,
                "vhost_socket": "/vhost.sock"
            }]);
        });
        check("net vhost_user rejects iommu", false, &|v| {
            v["memory"]["shared"] = json!(true);
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "vhost_user": true,
                "vhost_socket": "/vhost.sock",
                "iommu": true
            }]);
        });
        check(
            "net vhost_user rejects rate limiter presence",
            false,
            &|v| {
                v["memory"]["shared"] = json!(true);
                v["net"] = json!([{
                    "tap": "tap0",
                    "mac": "02:00:00:00:00:01",
                    "vhost_user": true,
                    "vhost_socket": "/vhost.sock",
                    "rate_limiter_config": {}
                }]);
            },
        );
        check("net vhost_user allows null rate limiter", true, &|v| {
            v["memory"]["shared"] = json!(true);
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "vhost_user": true,
                "vhost_socket": "/vhost.sock",
                "rate_limiter_config": null
            }]);
        });
        check("net pci_device_id 0", false, &|v| {
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "pci_device_id": 0
            }]);
        });
        check("net pci segment out of range", false, &|v| {
            v["net"] = json!([{
                "tap": "tap0",
                "mac": "02:00:00:00:00:01",
                "pci_segment": 1
            }]);
        });
    }

    #[test]
    fn disk_live_image_type_and_backing_files_reconciliation_is_conservative() {
        let (_dir, vm_dir) = config_vm_fixture();
        let disk = |image_type: Option<&str>, backing_files: Option<bool>| {
            let mut disk = json!({ "id": "disk0", "path": "/disk.img" });
            if let Some(image_type) = image_type {
                disk["image_type"] = json!(image_type);
            }
            if let Some(backing_files) = backing_files {
                disk["backing_files"] = json!(backing_files);
            }
            disk
        };
        let vhost_disk = |image_type: Option<&str>| {
            let mut disk = json!({
                "id": "vhost0",
                "vhost_user": true,
                "vhost_socket": "/vhost.sock"
            });
            if let Some(image_type) = image_type {
                disk["image_type"] = json!(image_type);
            }
            disk
        };
        let check = |name: &str,
                     expect_ok: bool,
                     persisted_disk: serde_json::Value,
                     snapshot_disk: serde_json::Value,
                     shared_memory: bool| {
            let mut persisted = base_persisted(&vm_dir);
            let mut snapshot = full_ch_default_config(&vm_dir);
            if shared_memory {
                persisted["memory"]["shared"] = json!(true);
                snapshot["memory"]["shared"] = json!(true);
            }
            persisted["disks"] = serde_json::Value::Array(vec![persisted_disk]);
            snapshot["disks"] = serde_json::Value::Array(vec![snapshot_disk]);
            let result = validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir);
            assert_eq!(result.is_ok(), expect_ok, "{name}: result={result:?}");
        };

        check(
            "absent image_type matches absent",
            true,
            disk(None, None),
            disk(None, None),
            false,
        );
        check(
            "absent image_type reconciles Raw",
            true,
            disk(None, None),
            disk(Some("Raw"), None),
            false,
        );
        check(
            "absent image_type reconciles Qcow2",
            true,
            disk(None, None),
            disk(Some("Qcow2"), None),
            false,
        );
        check(
            "absent image_type backing true reconciles Qcow2 backing false",
            true,
            disk(None, Some(true)),
            disk(Some("Qcow2"), Some(false)),
            false,
        );
        check(
            "absent image_type backing true rejects snapshot Qcow2 backing true",
            false,
            disk(None, Some(true)),
            disk(Some("Qcow2"), Some(true)),
            false,
        );
        check(
            "absent image_type backing false rejects snapshot Qcow2 backing true",
            false,
            disk(None, Some(false)),
            disk(Some("Qcow2"), Some(true)),
            false,
        );
        check(
            "absent image_type backing true reconciles Raw backing true",
            true,
            disk(None, Some(true)),
            disk(Some("Raw"), Some(true)),
            false,
        );
        check(
            "absent image_type backing false rejects snapshot Raw backing true",
            false,
            disk(None, Some(false)),
            disk(Some("Raw"), Some(true)),
            false,
        );
        check(
            "explicit Raw matches Raw",
            true,
            disk(Some("Raw"), None),
            disk(Some("Raw"), None),
            false,
        );
        check(
            "explicit Raw rejects Qcow2",
            false,
            disk(Some("Raw"), None),
            disk(Some("Qcow2"), None),
            false,
        );
        check(
            "explicit Raw rejects absent snapshot type",
            false,
            disk(Some("Raw"), None),
            disk(None, None),
            false,
        );
        check(
            "explicit Raw backing true matches same backing",
            true,
            disk(Some("Raw"), Some(true)),
            disk(Some("Raw"), Some(true)),
            false,
        );
        check(
            "explicit Qcow2 backing true matches same backing",
            true,
            disk(Some("Qcow2"), Some(true)),
            disk(Some("Qcow2"), Some(true)),
            false,
        );
        check(
            "explicit Qcow2 backing true rejects snapshot cleared backing",
            false,
            disk(Some("Qcow2"), Some(true)),
            disk(Some("Qcow2"), Some(false)),
            false,
        );
        check(
            "vhost_user disk never synthesizes image_type",
            false,
            vhost_disk(None),
            vhost_disk(Some("Raw")),
            true,
        );
        check(
            "vhost_user disk absent image_type matches absent",
            true,
            vhost_disk(None),
            vhost_disk(None),
            true,
        );
    }

    #[test]
    fn live_snapshot_mutations_reconcile_auto_ids_and_host_mac() {
        let (_dir, vm_dir) = config_vm_fixture();
        let mut persisted = base_persisted(&vm_dir);
        persisted["disks"] = json!([{ "path": "/disk.img" }]);
        persisted["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01" }]);
        let mut snapshot = full_ch_default_config(&vm_dir);
        snapshot["disks"] = json!([{ "path": "/disk.img", "id": "_disk0" }]);
        snapshot["net"] = json!([{
            "tap": "tap0",
            "mac": "02:00:00:00:00:01",
            "id": "_net1",
            "host_mac": "02:00:00:00:00:aa"
        }]);
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(())
        );

        // The shared device-id counter means the auto net id is _net1 after
        // _disk0, not _net0.
        let mut wrong_auto_id = snapshot.clone();
        wrong_auto_id["net"][0]["id"] = json!("_net0");
        assert!(
            validate_snapshot_config_against_persisted(&wrong_auto_id, &persisted, &vm_dir)
                .is_err()
        );

        // An explicit persisted host_mac stays exact-match.
        let mut explicit_host = persisted.clone();
        explicit_host["net"][0]["host_mac"] = json!("02:00:00:00:00:bb");
        assert!(
            validate_snapshot_config_against_persisted(&snapshot, &explicit_host, &vm_dir).is_err()
        );

        // vhost-user interfaces never synthesize host_mac.
        let mut vhost_persisted = base_persisted(&vm_dir);
        vhost_persisted["memory"]["shared"] = json!(true);
        vhost_persisted["net"] = json!([{
            "id": "net0",
            "tap": "tap0",
            "mac": "02:00:00:00:00:01",
            "vhost_user": true,
            "vhost_socket": "/vhost.sock"
        }]);
        let mut vhost_snapshot = full_ch_default_config(&vm_dir);
        vhost_snapshot["memory"]["shared"] = json!(true);
        vhost_snapshot["net"] = json!([{
            "id": "net0",
            "tap": "tap0",
            "mac": "02:00:00:00:00:01",
            "vhost_user": true,
            "vhost_socket": "/vhost.sock",
            "host_mac": "02:00:00:00:00:aa"
        }]);
        assert!(validate_snapshot_config_against_persisted(
            &vhost_snapshot,
            &vhost_persisted,
            &vm_dir
        )
        .is_err());
    }
    #[test]
    fn confined_vm_dir_removes_only_confined_real_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        let vm_dir = base.join("vms").join("vm-1");
        let nested = vm_dir.join("custom").join("run");
        fs::create_dir_all(&nested).unwrap();
        let api_socket = vm_dir.join("vm.sock");
        let serial_socket = nested.join("serial.sock");
        drop(std::os::unix::net::UnixListener::bind(&api_socket).unwrap());
        drop(std::os::unix::net::UnixListener::bind(&serial_socket).unwrap());
        let regular_socket_path = vm_dir.join("regular.sock");
        fs::write(&regular_socket_path, b"regular-preserved").unwrap();
        let outside_dir = base.join("outside");
        fs::create_dir_all(&outside_dir).unwrap();
        let outside_socket = outside_dir.join("outside.sock");
        drop(std::os::unix::net::UnixListener::bind(&outside_socket).unwrap());
        let outside_regular = base.join("outside-regular.sock");
        fs::write(&outside_regular, b"outside-preserved").unwrap();
        let link_leaf = vm_dir.join("link.sock");
        symlink(&outside_regular, &link_leaf).unwrap();
        let link_dir = vm_dir.join("linkdir");
        symlink(&outside_dir, &link_dir).unwrap();

        let vms_link = base.join("vms-link");
        symlink(base.join("vms"), &vms_link).unwrap();
        assert!(
            ConfinedVmDir::open(&vms_link.join("vm-1")).is_err(),
            "a symlinked ancestor must be rejected when pinning the vm dir"
        );

        let confined = ConfinedVmDir::open(&vm_dir).unwrap();
        assert_eq!(confined.canonical_path(), vm_dir.as_path());
        assert_eq!(
            confined.remove_unix_socket(&api_socket).unwrap(),
            ConfinedSocketCleanup::Removed
        );
        assert!(!api_socket.exists());
        assert_eq!(
            confined.remove_unix_socket(&serial_socket).unwrap(),
            ConfinedSocketCleanup::Removed,
            "nested custom sockets under the pinned vm dir must be removable"
        );
        assert!(!serial_socket.exists());
        assert_eq!(
            confined.remove_unix_socket(&regular_socket_path).unwrap(),
            ConfinedSocketCleanup::NotSocket
        );
        assert_eq!(
            fs::read(&regular_socket_path).unwrap(),
            b"regular-preserved",
            "cleanup must never unlink a regular file at a socket path"
        );
        assert_eq!(
            confined
                .remove_unix_socket(&vm_dir.join("missing.sock"))
                .unwrap(),
            ConfinedSocketCleanup::Missing
        );
        assert_eq!(
            confined
                .remove_unix_socket(&vm_dir.join("missing-dir").join("x.sock"))
                .unwrap(),
            ConfinedSocketCleanup::Missing
        );
        assert!(
            confined.remove_unix_socket(&outside_socket).is_err(),
            "a socket path outside the canonical vm dir must fail closed"
        );
        assert!(outside_socket.exists());
        assert!(confined.remove_unix_socket(&outside_regular).is_err());
        assert!(outside_regular.exists());
        assert!(
            confined.remove_unix_socket(&link_leaf).is_err(),
            "a symlink leaf must fail closed, not be unlinked or followed"
        );
        assert!(link_leaf.exists());
        assert_eq!(fs::read(&outside_regular).unwrap(), b"outside-preserved");
        assert!(
            confined
                .remove_unix_socket(&link_dir.join("outside.sock"))
                .is_err(),
            "a symlink ancestor must fail closed"
        );
        assert!(outside_socket.exists());
        assert!(confined
            .remove_unix_socket(Path::new("relative.sock"))
            .is_err());
        assert!(confined.remove_unix_socket(&vm_dir).is_err());
        assert!(confined
            .remove_unix_socket(&base.join("vms").join("vm-1-other").join("x.sock"))
            .is_err());
    }

    #[test]
    fn confined_vm_dir_pidfile_io_is_bounded_nofollow_and_atomic() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = real_temp_dir();
        let base = fs::canonicalize(dir.path()).unwrap();
        let vm_dir = base.join("vms").join("vm-1");
        fs::create_dir_all(&vm_dir).unwrap();
        let confined = ConfinedVmDir::open(&vm_dir).unwrap();
        let pid_path = vm_dir.join("ch.pid");
        assert_eq!(confined.read_pid_file("ch.pid"), None);

        confined.write_pid_file_atomic("ch.pid", 4242).unwrap();
        assert_eq!(confined.read_pid_file("ch.pid"), Some(4242));
        let mode = fs::symlink_metadata(&pid_path)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "pidfile must be private");

        // A symlink leaf is never followed for reads; an atomic write must
        // replace the symlink entry itself and leave its target untouched.
        let target = base.join("pid-target");
        fs::write(&target, b"9999").unwrap();
        fs::remove_file(&pid_path).unwrap();
        symlink(&target, &pid_path).unwrap();
        assert_eq!(confined.read_pid_file("ch.pid"), None);
        assert_eq!(fs::read(&target).unwrap(), b"9999");
        confined.write_pid_file_atomic("ch.pid", 777).unwrap();
        assert_eq!(confined.read_pid_file("ch.pid"), Some(777));
        assert!(fs::symlink_metadata(&pid_path)
            .unwrap()
            .file_type()
            .is_file());
        assert_eq!(fs::read(&target).unwrap(), b"9999");

        // Regular-file removal refuses a symlink leaf (target intact), then
        // removes a genuine regular pidfile.
        fs::remove_file(&pid_path).unwrap();
        symlink(&target, &pid_path).unwrap();
        confined.remove_regular_file_if_present("ch.pid").unwrap();
        assert!(fs::symlink_metadata(&pid_path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&target).unwrap(), b"9999");
        fs::remove_file(&pid_path).unwrap();
        fs::write(&pid_path, b"1").unwrap();
        confined.remove_regular_file_if_present("ch.pid").unwrap();
        assert!(!pid_path.exists());
        confined.remove_regular_file_if_present("ch.pid").unwrap();

        // Reads are bounded: a pid followed by enough whitespace to parse
        // under trim() is still rejected when the file exceeds the byte cap.
        let oversized = format!("4242{}", " ".repeat(MAX_PID_FILE_BYTES as usize + 1));
        fs::write(&pid_path, oversized).unwrap();
        assert_eq!(confined.read_pid_file("ch.pid"), None);
        fs::write(&pid_path, b"not-a-pid").unwrap();
        assert_eq!(confined.read_pid_file("ch.pid"), None);
        fs::remove_file(&pid_path).unwrap();
        assert_eq!(confined.read_pid_file("ch.pid"), None);

        let vms_link = base.join("vms-link");
        symlink(base.join("vms"), &vms_link).unwrap();
        assert!(
            ConfinedVmDir::open(&vms_link.join("vm-1")).is_err(),
            "symlinked pid directory ancestors must be rejected"
        );
    }

    #[test]
    fn stage_confined_snapshot_streams_memory_ranges_across_chunks() {
        use std::os::unix::fs::PermissionsExt as _;

        let ctx = snapshot_ctx("vm-1");
        let len = STAGE_COPY_CHUNK_BYTES * 2 + 123;
        let memory: Vec<u8> = (0..len).map(|index| (index % 251) as u8).collect();
        fs::write(ctx.snapshot.join(SNAPSHOT_MEMORY_RANGES_FILE), &memory).unwrap();

        let inspected = inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").unwrap();
        assert_eq!(inspected.config, base_persisted(&ctx.vm_dir));
        let staged = stage_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").unwrap();
        assert_eq!(
            fs::read(staged.staging_path.join(SNAPSHOT_MEMORY_RANGES_FILE)).unwrap(),
            memory,
            "streamed memory-ranges copy must match across chunk boundaries"
        );
        for (name, _max, _label) in SNAPSHOT_ARTIFACTS {
            let mode = fs::symlink_metadata(staged.staging_path.join(name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(
                mode & 0o777,
                0o400,
                "staged {name} must be readable-only 0400"
            );
        }
        let staging_path = staged.staging_path.clone();
        staged.cleanup();
        assert!(!staging_path.exists());

        // A sparse file at the exact 256 MiB bound is accepted by metadata
        // validation without buffering its contents.
        let ctx = snapshot_ctx("vm-1");
        let memory_file = File::create(ctx.snapshot.join(SNAPSHOT_MEMORY_RANGES_FILE)).unwrap();
        memory_file
            .set_len(MAX_SNAPSHOT_MEMORY_RANGES_BYTES)
            .unwrap();
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_ok());

        // A multi-megabyte sparse memory-ranges streams through the fixed
        // chunk buffer into an independent staged copy and cleans up.
        let ctx = snapshot_ctx("vm-1");
        let large_len = (STAGE_COPY_CHUNK_BYTES * 64) as u64;
        let memory_path = ctx.snapshot.join(SNAPSHOT_MEMORY_RANGES_FILE);
        let mut source = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&memory_path)
            .unwrap();
        source.set_len(large_len).unwrap();
        source.seek(SeekFrom::Start(0)).unwrap();
        source.write_all(b"head-marker").unwrap();
        source.seek(SeekFrom::Start(large_len - 11)).unwrap();
        source.write_all(b"tail-marker").unwrap();
        source.sync_all().unwrap();
        let staged = stage_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").unwrap();
        let staged_memory = staged.staging_path.join(SNAPSHOT_MEMORY_RANGES_FILE);
        assert_eq!(fs::metadata(&staged_memory).unwrap().len(), large_len);
        let mut staged_file = File::open(&staged_memory).unwrap();
        let mut head = [0u8; 11];
        staged_file.read_exact(&mut head).unwrap();
        assert_eq!(&head, b"head-marker");
        staged_file.seek(SeekFrom::Start(large_len - 11)).unwrap();
        let mut tail = [0u8; 11];
        staged_file.read_exact(&mut tail).unwrap();
        assert_eq!(&tail, b"tail-marker");
        let staging_path = staged.staging_path.clone();
        staged.cleanup();
        assert!(!staging_path.exists());

        // Oversized memory-ranges fails before leaving any staging dir behind.
        let ctx = snapshot_ctx("vm-1");
        let memory_file = File::create(ctx.snapshot.join(SNAPSHOT_MEMORY_RANGES_FILE)).unwrap();
        memory_file
            .set_len(MAX_SNAPSHOT_MEMORY_RANGES_BYTES + 1)
            .unwrap();
        assert!(stage_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_err());
        let leftovers: Vec<_> = fs::read_dir(&ctx.vm_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".restore-staging-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "rejected oversized memory-ranges must leave no staging dirs: {leftovers:?}"
        );
    }

    #[test]
    fn memory_ranges_limit_tracks_config_memory_size() {
        assert_eq!(
            snapshot_memory_ranges_max_bytes(br#"{"memory":{"size":4294967296}}"#).unwrap(),
            4 * 1024 * 1024 * 1024
        );
        assert_eq!(
            snapshot_memory_ranges_max_bytes(
                br#"{"memory":{"size":1073741824,"hotplug_size":1073741824,"hotplugged_size":1024}}"#
            )
            .unwrap(),
            2 * 1024 * 1024 * 1024 + 1024
        );
        assert_eq!(
            snapshot_memory_ranges_max_bytes(br#"{"cpus":{}}"#).unwrap(),
            MAX_SNAPSHOT_MEMORY_RANGES_BYTES
        );
        assert_eq!(
            snapshot_memory_ranges_max_bytes(br#"{"memory":{"size":18446744073709551615}}"#)
                .unwrap(),
            MAX_SNAPSHOT_MEMORY_RANGES_ABSOLUTE_BYTES,
            "untrusted config memory must be clamped to the absolute ceiling"
        );
        assert!(snapshot_memory_ranges_max_bytes(br#"{"memory":{"size":-1}}"#).is_err());
        assert!(snapshot_memory_ranges_max_bytes(
            br#"{"memory":{"size":18446744073709551615,"hotplug_size":1}}"#
        )
        .is_err());

        // Inspect accepts a CH-v53-sized guest memory image up to configured
        // RAM without reading or buffering it, and rejects one page beyond.
        let ctx = snapshot_ctx("vm-1");
        let config_path = ctx.snapshot.join(SNAPSHOT_CONFIG_FILE);
        let mut config: serde_json::Value =
            serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
        let four_gib = 4u64 * 1024 * 1024 * 1024;
        config["memory"]["size"] = serde_json::json!(four_gib);
        fs::write(&config_path, serde_json::to_vec(&config).unwrap()).unwrap();
        let memory = File::create(ctx.snapshot.join(SNAPSHOT_MEMORY_RANGES_FILE)).unwrap();
        memory.set_len(four_gib).unwrap();
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_ok());
        memory.set_len(four_gib + 1).unwrap();
        assert!(inspect_confined_snapshot(&ctx.runtime, "vm-1", "snap-1").is_err());
    }

    /// #1252a: disk/net queue defaults normalize equal to absent, non-default
    /// queue values round-trip, and any queue difference is a definition
    /// mismatch during snapshot/restore comparison.
    #[test]
    fn multiqueue_queue_defaults_nondefault_round_trip_and_mismatch_are_exact() {
        let (_dir, vm_dir) = config_vm_fixture();
        let disk_path = vm_dir.join("disk-a.img").to_string_lossy().into_owned();

        // Old payload (no queue keys) equals CH's explicit defaults.
        let mut persisted = base_persisted(&vm_dir);
        persisted["disks"] = json!([{ "id": "disk-a", "path": disk_path }]);
        persisted["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01" }]);
        let mut snapshot = persisted.clone();
        snapshot["disks"][0]["num_queues"] = json!(1);
        snapshot["disks"][0]["queue_size"] = json!(128);
        snapshot["net"][0]["num_queues"] = json!(2);
        snapshot["net"][0]["queue_size"] = json!(256);
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(()),
            "absent queue keys and explicit CH defaults must compare equal"
        );

        // Non-default queues round-trip at 4 boot vCPUs.
        let mut persisted4 = base_persisted(&vm_dir);
        persisted4["cpus"] = json!({ "boot_vcpus": 4, "max_vcpus": 4 });
        persisted4["disks"] = json!([{
            "id": "disk-a",
            "path": disk_path,
            "num_queues": 4,
        }]);
        persisted4["net"] = json!([{
            "tap": "tap0",
            "mac": "02:00:00:00:00:01",
            "num_queues": 8,
        }]);
        let mut explicit4 = persisted4.clone();
        explicit4["disks"][0]["queue_size"] = json!(128);
        explicit4["net"][0]["queue_size"] = json!(256);
        assert_eq!(
            validate_snapshot_config_against_persisted(&explicit4, &persisted4, &vm_dir),
            Ok(()),
            "non-default queues plus explicit default sizes must round-trip"
        );

        // Every queue difference is a mismatch, in either direction.
        for (section, key, value) in [
            ("disks", "num_queues", json!(2)),
            ("disks", "queue_size", json!(64)),
            ("net", "num_queues", json!(4)),
            ("net", "queue_size", json!(128)),
        ] {
            let mut changed_snapshot = explicit4.clone();
            changed_snapshot[section][0][key] = value.clone();
            assert!(
                validate_snapshot_config_against_persisted(&changed_snapshot, &persisted4, &vm_dir)
                    .is_err(),
                "snapshot {section}.{key}={value} must not match persisted"
            );
            let mut changed_persisted = persisted4.clone();
            changed_persisted[section][0][key] = value.clone();
            assert!(
                validate_snapshot_config_against_persisted(&explicit4, &changed_persisted, &vm_dir)
                    .is_err(),
                "persisted {section}.{key}={value} must not match snapshot"
            );
        }

        // A non-default snapshot queue value never matches a legacy absent
        // payload, and malformed net odd queues fail schema validation.
        let mut nondefault_snapshot = snapshot.clone();
        nondefault_snapshot["disks"][0]["num_queues"] = json!(4);
        nondefault_snapshot["cpus"]["boot_vcpus"] = json!(4);
        nondefault_snapshot["cpus"]["max_vcpus"] = json!(4);
        assert!(
            validate_snapshot_config_against_persisted(&nondefault_snapshot, &persisted, &vm_dir)
                .is_err(),
            "a non-default snapshot queue layout must not match a legacy payload"
        );
        assert_schema_patch(&vm_dir, "net odd num_queues", false, &|value| {
            value["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01", "num_queues": 3 }]);
        });
        assert_schema_patch(&vm_dir, "disk zero num_queues", false, &|value| {
            value["disks"] = json!([{ "path": "/disk.img", "num_queues": 0 }]);
        });
    }

    /// #1252b: MTU normalization must make absent and explicit CH default
    /// 1500 compare equal, round-trip non-default values exactly, refuse
    /// mismatch in either direction, and fail closed on malformed values.
    #[test]
    fn net_mtu_defaults_nondefault_round_trip_and_mismatch_are_exact() {
        let (_dir, vm_dir) = config_vm_fixture();

        let mut persisted = base_persisted(&vm_dir);
        persisted["net"] = json!([{ "tap": "tap0", "mac": "02:00:00:00:00:01" }]);
        let mut explicit_default = persisted.clone();
        explicit_default["net"][0]["mtu"] = json!(1500);
        assert_eq!(
            validate_snapshot_config_against_persisted(&explicit_default, &persisted, &vm_dir),
            Ok(()),
            "absent MTU and explicit CH default 1500 must compare equal"
        );
        assert_eq!(
            validate_snapshot_config_against_persisted(&persisted, &explicit_default, &vm_dir),
            Ok(())
        );

        let mut nondefault = persisted.clone();
        nondefault["net"][0]["mtu"] = json!(1400);
        assert_eq!(
            validate_snapshot_config_against_persisted(&nondefault, &nondefault.clone(), &vm_dir),
            Ok(()),
            "non-default MTU must round-trip"
        );
        assert!(
            validate_snapshot_config_against_persisted(&nondefault, &persisted, &vm_dir).is_err(),
            "non-default snapshot MTU must not match absent persisted MTU"
        );
        assert!(
            validate_snapshot_config_against_persisted(&persisted, &nondefault, &vm_dir).is_err(),
            "absent snapshot MTU must not match non-default persisted MTU"
        );

        for (snapshot_mtu, persisted_mtu) in [(1400, 1450), (1450, 1400)] {
            let mut snapshot = persisted.clone();
            snapshot["net"][0]["mtu"] = json!(snapshot_mtu);
            let mut expected = persisted.clone();
            expected["net"][0]["mtu"] = json!(persisted_mtu);
            assert!(
                validate_snapshot_config_against_persisted(&snapshot, &expected, &vm_dir).is_err(),
                "MTU {snapshot_mtu} must not match {persisted_mtu}"
            );
        }

        for (label, mtu) in [
            ("zero", json!(0)),
            ("below minimum", json!(1279)),
            ("above maximum", json!(9001)),
            ("string", json!("1400")),
            ("negative", json!(-1)),
            ("fractional", json!(1400.5)),
        ] {
            let mut invalid = persisted.clone();
            invalid["net"][0]["mtu"] = mtu.clone();
            assert!(
                validate_snapshot_config_against_persisted(&invalid, &persisted, &vm_dir).is_err(),
                "{label} snapshot MTU must fail closed"
            );
            assert!(
                validate_snapshot_config_against_persisted(&persisted, &invalid, &vm_dir).is_err(),
                "{label} persisted MTU must fail closed"
            );
            assert_schema_patch(&vm_dir, &format!("net mtu {label}"), false, &|value| {
                value["net"] = json!([{
                    "tap": "tap0",
                    "mac": "02:00:00:00:00:01",
                    "mtu": mtu.clone()
                }]);
            });
        }

        for mtu in [1280, 9000] {
            let mut valid = persisted.clone();
            valid["net"][0]["mtu"] = json!(mtu);
            assert_eq!(
                validate_snapshot_config_against_persisted(&valid, &valid.clone(), &vm_dir),
                Ok(()),
                "boundary MTU {mtu} must round-trip"
            );
        }
    }
    #[test]
    fn restore_config_validation_refuses_cpu_topology_and_core_scheduling_mismatch() {
        let (_dir, vm_dir) = config_vm_fixture();
        let mut persisted = base_persisted(&vm_dir);
        persisted["cpus"]["max_vcpus"] = json!(2);
        persisted["cpus"]["topology"] = json!({
            "threads_per_core": 1,
            "cores_per_die": 2,
            "dies_per_package": 1,
            "packages": 1
        });
        persisted["cpus"]["core_scheduling"] = json!("Off");
        let mut snapshot = full_ch_default_config(&vm_dir);
        snapshot["cpus"]["max_vcpus"] = json!(2);
        snapshot["cpus"]["topology"] = json!({
            "threads_per_core": 1,
            "cores_per_die": 2,
            "dies_per_package": 1,
            "packages": 1
        });
        snapshot["cpus"]["core_scheduling"] = json!("Off");
        assert_eq!(
            validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
            Ok(()),
            "matching explicit topology/core_scheduling must normalize equal"
        );

        let mut topology_mismatch = snapshot.clone();
        topology_mismatch["cpus"]["topology"] = json!({
            "threads_per_core": 2,
            "cores_per_die": 1,
            "dies_per_package": 1,
            "packages": 1
        });
        assert!(
            validate_snapshot_config_against_persisted(&topology_mismatch, &persisted, &vm_dir)
                .is_err(),
            "different valid topology must be refused as a mismatch"
        );

        let mut schedule_mismatch = snapshot.clone();
        schedule_mismatch["cpus"]["core_scheduling"] = json!("Vcpu");
        assert!(
            validate_snapshot_config_against_persisted(&schedule_mismatch, &persisted, &vm_dir)
                .is_err(),
            "different core_scheduling must be refused as a mismatch"
        );

        let mut default_schedule = snapshot.clone();
        default_schedule["cpus"]["core_scheduling"] = json!("Vm");
        assert!(
            validate_snapshot_config_against_persisted(&default_schedule, &persisted, &vm_dir)
                .is_err(),
            "Cloud Hypervisor default Vm must not silently match explicit Off"
        );

        let mut persisted_default = base_persisted(&vm_dir);
        persisted_default["cpus"]["max_vcpus"] = json!(2);

        let mut snapshot_explicit_topology = full_ch_default_config(&vm_dir);
        snapshot_explicit_topology["cpus"]["max_vcpus"] = json!(2);
        snapshot_explicit_topology["cpus"]["topology"] = json!({
            "threads_per_core": 2,
            "cores_per_die": 1,
            "dies_per_package": 1,
            "packages": 1
        });
        assert!(
            validate_snapshot_config_against_persisted(
                &snapshot_explicit_topology,
                &persisted_default,
                &vm_dir
            )
            .is_err(),
            "explicit non-default live topology must not match absent persisted opt-in"
        );

        let mut snapshot_explicit_schedule = full_ch_default_config(&vm_dir);
        snapshot_explicit_schedule["cpus"]["max_vcpus"] = json!(2);
        snapshot_explicit_schedule["cpus"]["core_scheduling"] = json!("Off");
        assert!(
            validate_snapshot_config_against_persisted(
                &snapshot_explicit_schedule,
                &persisted_default,
                &vm_dir
            )
            .is_err(),
            "explicit live core_scheduling must not match absent persisted opt-in"
        );

        // Cloud Hypervisor's derived-default topology (1,max_vcpus,1,1) and
        // default core_scheduling Vm normalize to absence by design, so they
        // are equivalent to an absent persisted opt-in.
        let mut snapshot_ch_defaults = full_ch_default_config(&vm_dir);
        snapshot_ch_defaults["cpus"]["max_vcpus"] = json!(2);
        snapshot_ch_defaults["cpus"]["topology"] = json!({
            "threads_per_core": 1,
            "cores_per_die": 2,
            "dies_per_package": 1,
            "packages": 1
        });
        assert_eq!(
            validate_snapshot_config_against_persisted(
                &snapshot_ch_defaults,
                &persisted_default,
                &vm_dir
            ),
            Ok(()),
            "Cloud Hypervisor derived-default topology/default Vm normalize equivalent to absence"
        );
    }

    #[test]
    fn balloon_restore_marker_normalizes_and_validates_balloon_strictly() {
        let dir = real_temp_dir();
        let vm_dir = dir.path().join("vm");
        std::fs::create_dir_all(&vm_dir).unwrap();

        // Absent balloon on both sides preserves pre-#1254 configs.
        let plain = base_persisted(&vm_dir);
        assert_eq!(
            normalize_config(&plain, ConfigSource::Persisted, "config").unwrap(),
            normalize_config(&plain, ConfigSource::Snapshot, "snapshot").unwrap()
        );

        let mut with_balloon = plain.clone();
        with_balloon["balloon"] = json!({
            "size": 256,
            "deflate_on_oom": true,
            "free_page_reporting": false
        });
        assert_eq!(
            normalize_config(&with_balloon, ConfigSource::Persisted, "config").unwrap()["balloon"],
            json!({
                "size": 256,
                "deflate_on_oom": true,
                "free_page_reporting": false
            })
        );
        // Matching snapshot/persisted configs carrying balloon round-trip.
        assert_eq!(
            validate_snapshot_config_against_persisted(&with_balloon, &with_balloon, &vm_dir),
            Ok(())
        );

        // A snapshot/persisted balloon mismatch (size or feature flag) is refused.
        for mutate in [
            |v: &mut serde_json::Value| v["balloon"]["size"] = json!(512),
            |v: &mut serde_json::Value| v["balloon"]["deflate_on_oom"] = json!(false),
            |v: &mut serde_json::Value| v["balloon"]["free_page_reporting"] = json!(true),
        ] {
            let mut other = with_balloon.clone();
            mutate(&mut other);
            let error = validate_snapshot_config_against_persisted(&other, &with_balloon, &vm_dir)
                .expect_err("balloon mismatch must fail closed");
            assert!(error.contains("snapshot config does not match"), "{error}");
            let error = validate_snapshot_config_against_persisted(&with_balloon, &other, &vm_dir)
                .expect_err("persisted balloon mismatch must fail closed");
            assert!(error.contains("snapshot config does not match"), "{error}");
        }
        // Present vs absent is also a mismatch.
        assert!(
            validate_snapshot_config_against_persisted(&with_balloon, &plain, &vm_dir).is_err()
        );
        assert!(
            validate_snapshot_config_against_persisted(&plain, &with_balloon, &vm_dir).is_err()
        );

        // Malformed shapes: missing keys, unknown keys, wrong types, bound > i64.
        for bad in [
            json!({}),
            json!({"size": 0, "deflate_on_oom": true}),
            json!({"size": 0, "deflate_on_oom": true, "free_page_reporting": true, "extra": 1}),
            json!({"size": "0", "deflate_on_oom": true, "free_page_reporting": true}),
            json!({"size": -1, "deflate_on_oom": true, "free_page_reporting": true}),
            json!({"size": u64::MAX, "deflate_on_oom": true, "free_page_reporting": true}),
            json!({"size": 0, "deflate_on_oom": "true", "free_page_reporting": true}),
        ] {
            let mut config = plain.clone();
            config["balloon"] = bad;
            assert!(
                normalize_config(&config, ConfigSource::Persisted, "config").is_err(),
                "malformed balloon must fail closed: {config}"
            );
        }

        // Semantic bound: size must be strictly below memory.size and memory > 0.
        for (size, memory) in [(1024u64, 1024u64), (2048, 1024), (0, 0)] {
            let mut bad = plain.clone();
            bad["memory"]["size"] = json!(memory);
            bad["balloon"] = json!({
                "size": size,
                "deflate_on_oom": true,
                "free_page_reporting": true
            });
            assert!(
                normalize_config(&bad, ConfigSource::Persisted, "config").is_err(),
                "size {size} with memory {memory} must be refused"
            );
        }
    }

    #[test]
    fn balloon_restore_marker_accepts_ch_v53_pci_common_defaults_and_refuses_nondefaults() {
        let dir = real_temp_dir();
        let vm_dir = dir.path().join("vm");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let mut persisted = base_persisted(&vm_dir);
        persisted["balloon"] = json!({
            "size": 256,
            "deflate_on_oom": true,
            "free_page_reporting": true
        });
        let canonical_balloon = normalize_config(&persisted, ConfigSource::Persisted, "config")
            .unwrap()["balloon"]
            .clone();

        // Cloud Hypervisor v53 snapshot configs emit `pci_segment: 0` and skip
        // false/None PCI common fields. Both explicit-default and omitted PCI
        // forms must normalize equal to the persisted three-key CHV payload.
        for snapshot_balloon in [
            json!({
                "pci_segment": 0,
                "size": 256,
                "deflate_on_oom": true,
                "free_page_reporting": true
            }),
            json!({
                "pci_segment": 0,
                "size": 256,
                "deflate_on_oom": true,
                "free_page_reporting": true,
                "id": null,
                "iommu": false,
                "pci_device_id": null
            }),
        ] {
            let mut snapshot = full_ch_default_config(&vm_dir);
            snapshot["balloon"] = snapshot_balloon;
            assert_eq!(
                normalize_config(&snapshot, ConfigSource::Snapshot, "snapshot").unwrap()["balloon"],
                canonical_balloon
            );
            assert_eq!(
                validate_snapshot_config_against_persisted(&snapshot, &persisted, &vm_dir),
                Ok(())
            );
        }

        // Non-default PCI fields are retained in normalized output and refused
        // fail-closed on snapshot/persisted drift rather than silently dropped.
        let mut persisted_two_segments = persisted.clone();
        persisted_two_segments["platform"] = json!({ "num_pci_segments": 2 });
        let mut snapshot_segment_one = full_ch_default_config(&vm_dir);
        snapshot_segment_one["platform"] = json!({ "num_pci_segments": 2 });
        snapshot_segment_one["balloon"] = json!({
            "pci_segment": 1,
            "size": 256,
            "deflate_on_oom": true,
            "free_page_reporting": true
        });
        assert_eq!(
            normalize_config(&snapshot_segment_one, ConfigSource::Snapshot, "snapshot").unwrap()
                ["balloon"]["pci_segment"],
            json!(1)
        );
        let error = validate_snapshot_config_against_persisted(
            &snapshot_segment_one,
            &persisted_two_segments,
            &vm_dir,
        )
        .expect_err("non-default pci_segment drift must fail closed");
        assert!(error.contains("snapshot config does not match"), "{error}");

        let mut nondefault = snapshot_segment_one.clone();
        nondefault["balloon"]["iommu"] = json!(true);
        nondefault["balloon"]["id"] = json!("balloon0");
        nondefault["balloon"]["pci_device_id"] = json!(5);
        let normalized_nondefault =
            normalize_config(&nondefault, ConfigSource::Snapshot, "snapshot").unwrap();
        assert_eq!(normalized_nondefault["balloon"]["pci_segment"], json!(1));
        assert_eq!(normalized_nondefault["balloon"]["iommu"], json!(true));
        assert_eq!(normalized_nondefault["balloon"]["id"], json!("balloon0"));
        assert_eq!(normalized_nondefault["balloon"]["pci_device_id"], json!(5));
        assert!(validate_snapshot_config_against_persisted(
            &nondefault,
            &persisted_two_segments,
            &vm_dir
        )
        .is_err());

        // Out-of-range segment, missing required IOMMU, and invalid device id
        // are all refused by semantic validation.
        let mut out_of_range = snapshot_segment_one.clone();
        out_of_range["balloon"]["pci_segment"] = json!(2);
        let error = validate_snapshot_config_against_persisted(
            &out_of_range,
            &persisted_two_segments,
            &vm_dir,
        )
        .expect_err("out-of-range balloon pci_segment must fail closed");
        assert!(
            error.contains("must be less than the number of PCI segments"),
            "{error}"
        );

        let mut iommu_required = snapshot_segment_one.clone();
        iommu_required["platform"] = json!({
            "num_pci_segments": 2,
            "iommu_segments": [1]
        });
        let mut persisted_iommu = persisted_two_segments.clone();
        persisted_iommu["platform"] = json!({
            "num_pci_segments": 2,
            "iommu_segments": [1]
        });
        let error =
            validate_snapshot_config_against_persisted(&iommu_required, &persisted_iommu, &vm_dir)
                .expect_err("balloon on an IOMMU segment without iommu must fail closed");
        assert!(error.contains("iommu must be true"), "{error}");

        for bad_device_id in [0u64, 32] {
            let mut with_id = persisted.clone();
            with_id["balloon"]["pci_device_id"] = json!(bad_device_id);
            let error = normalize_config(&with_id, ConfigSource::Persisted, "config")
                .expect_err("out-of-range balloon pci_device_id must fail closed");
            assert!(error.contains("pci_device_id"), "{error}");
        }

        // Malformed PCI common field types fail strict normalization.
        for bad in [
            json!({"size": 256, "deflate_on_oom": true, "free_page_reporting": true, "id": 1}),
            json!({"size": 256, "deflate_on_oom": true, "free_page_reporting": true, "iommu": "false"}),
            json!({"size": 256, "deflate_on_oom": true, "free_page_reporting": true, "pci_segment": "0"}),
            json!({"size": 256, "deflate_on_oom": true, "free_page_reporting": true, "pci_segment": -1}),
            json!({"size": 256, "deflate_on_oom": true, "free_page_reporting": true, "pci_segment": 65536}),
            json!({"size": 256, "deflate_on_oom": true, "free_page_reporting": true, "pci_device_id": "1"}),
            json!({"size": 256, "deflate_on_oom": true, "free_page_reporting": true, "pci_device_id": 256}),
            json!({"size": 256, "deflate_on_oom": true, "free_page_reporting": true, "pci_device_id": -1}),
        ] {
            let mut config = persisted.clone();
            config["balloon"] = bad;
            assert!(
                normalize_config(&config, ConfigSource::Persisted, "config").is_err(),
                "malformed balloon PCI common field must fail closed: {config}"
            );
        }

        // Reserved and duplicate explicit balloon device ids are refused like
        // the other single PCI devices.
        let mut reserved = persisted.clone();
        reserved["balloon"]["id"] = json!("__balloon");
        let error = normalize_config(&reserved, ConfigSource::Persisted, "config")
            .expect_err("reserved balloon id must fail closed");
        assert!(error.contains("reserved"), "{error}");

        let mut duplicate = persisted.clone();
        duplicate["balloon"]["id"] = json!("shared-id");
        duplicate["console"] = json!({ "mode": "Off", "id": "shared-id" });
        let error = normalize_config(&duplicate, ConfigSource::Persisted, "config")
            .expect_err("duplicate balloon id must fail closed");
        assert!(error.contains("duplicate device identifier"), "{error}");
    }

    #[test]
    fn persisted_balloon_matches_definition_helper_refuses_drift_and_bounds() {
        use chv_common::balloon::BalloonConfig;
        let dir = real_temp_dir();
        let vm_dir = dir.path().join("vm");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let plain = base_persisted(&vm_dir);
        let expected = BalloonConfig {
            enabled: true,
            size_bytes: 256,
            deflate_on_oom: false,
            free_page_reporting: true,
        };
        let expected_json = expected.to_ch_json().unwrap();
        let mut persisted = plain.clone();
        persisted["balloon"] = expected_json.clone();

        assert!(validate_persisted_balloon_matches_config(&plain, None).is_ok());
        assert!(validate_persisted_balloon_matches_config(&persisted, Some(&expected)).is_ok());
        // Drift on either side is refused.
        assert!(validate_persisted_balloon_matches_config(&plain, Some(&expected)).is_err());
        assert!(validate_persisted_balloon_matches_config(&persisted, None).is_err());
        let mut different = expected;
        different.size_bytes = 512;
        assert!(validate_persisted_balloon_matches_config(&persisted, Some(&different)).is_err());
        // Persisted out-of-bounds is refused even when it matches the expected shape.
        let mut at_ram = persisted.clone();
        at_ram["balloon"]["size"] = json!(1024);
        assert!(validate_persisted_balloon_matches_config(&at_ram, Some(&expected)).is_err());
    }

    #[test]
    fn persisted_hugepage_policy_matches_definition_and_refuses_divergence() {
        let dir = real_temp_dir();
        let vm_dir = dir.path().join("vm");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let mut config = base_persisted(&vm_dir);
        // base_persisted uses a 4 MiB memory size; keep hugepage tests aligned.
        config["memory"]["size"] = json!(4_194_304);

        assert!(validate_persisted_hugepage_policy_matches_config(&config, None, None).is_ok());
        assert!(
            validate_persisted_hugepage_policy_matches_config(&config, Some(false), None).is_ok()
        );
        assert!(
            validate_persisted_hugepage_policy_matches_config(&config, Some(true), None).is_err()
        );

        config["memory"]["hugepages"] = json!(true);
        assert!(
            validate_persisted_hugepage_policy_matches_config(&config, Some(true), None).is_ok()
        );
        assert!(validate_persisted_hugepage_policy_matches_config(
            &config,
            Some(true),
            Some(2_097_152)
        )
        .is_err());
        config["memory"]["hugepage_size"] = json!(2_097_152);
        assert!(validate_persisted_hugepage_policy_matches_config(
            &config,
            Some(true),
            Some(2_097_152)
        )
        .is_ok());
        assert!(validate_persisted_hugepage_policy_matches_config(
            &config,
            Some(true),
            Some(1_073_741_824)
        )
        .is_err());
        assert!(
            validate_persisted_hugepage_policy_matches_config(&config, Some(true), None).is_err()
        );
        let mut no_memory = config.clone();
        no_memory.as_object_mut().unwrap().remove("memory");
        assert!(validate_persisted_hugepage_policy_matches_config(&no_memory, None, None).is_ok());
        assert!(
            validate_persisted_hugepage_policy_matches_config(&no_memory, Some(true), None)
                .is_err()
        );
    }
}
