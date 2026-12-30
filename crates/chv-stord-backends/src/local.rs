use crate::r#trait::{
    validate_write_bounds, ArtifactStat, BackendHealth, SnapshotObservation, StorageBackend,
    VolumeExport, WriteCanaryCapability, WriteCanaryFingerprint, DIRTY_TRACKING_BLOCK_SIZE,
    MAX_DIRTY_TRACKING_VOLUME_SIZE_BYTES,
};
use async_trait::async_trait;
use chv_common::types::{BackendLocator, DevicePolicy};
use chv_errors::ChvError;
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::RwLock;
use tracing::{info, warn};

const DEFAULT_SPARSE_SIZE_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// Per-creation identity stored on every local snapshot artifact.
///
/// A metadata tuple (dev/inode/size/mtime/ctime) is not unique: inodes are
/// reused immediately after unlink and timestamp granularity collapses
/// same-size recreate cycles. This extended attribute is generated randomly
/// when the snapshot temporary is written, before the atomic publish rename,
/// and travels with the inode. Core-managed deletion records it durably and
/// fails closed when it is absent or different, so a same-name replacement is
/// never deleted by an operation that observed an earlier artifact.
const SNAPSHOT_IDENTITY_XATTR: &CStr = c"user.chv.snapshot.identity";
const SNAPSHOT_IDENTITY_PREFIX: &str = "v1:";
/// Private directory holding verified-delete quarantine entries. A crash
/// between the quarantine rename and unlink can leave one entry here; pending
/// Core delete replay sweeps entries whose identity matches its claim.
const SNAPSHOT_QUARANTINE_DIR: &str = ".chv-snapshot-quarantine";

fn new_snapshot_identity() -> String {
    format!(
        "{SNAPSHOT_IDENTITY_PREFIX}{}",
        uuid::Uuid::new_v4().simple()
    )
}

/// Attach a fresh per-creation identity to the open snapshot temporary.
fn bind_snapshot_identity_fd(fd: RawFd) -> std::io::Result<String> {
    let identity = new_snapshot_identity();
    let value = identity.as_bytes();
    // SAFETY: `fd` is a live descriptor for the temporary we own and both
    // pointers/lengths describe valid buffers for the duration of the call.
    let rc = unsafe {
        libc::fsetxattr(
            fd,
            SNAPSHOT_IDENTITY_XATTR.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(identity)
}

/// Read the per-creation identity from an open snapshot descriptor. Missing,
/// empty, or malformed values yield `None` so the caller fails closed instead
/// of licensing a name-only delete.
fn read_snapshot_identity_fd(fd: RawFd) -> std::io::Result<Option<String>> {
    // SAFETY: a null buffer with size 0 asks Linux for the required length.
    let len = unsafe {
        libc::fgetxattr(
            fd,
            SNAPSHOT_IDENTITY_XATTR.as_ptr(),
            std::ptr::null_mut(),
            0,
        )
    };
    if len < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENODATA) {
            return Ok(None);
        }
        return Err(error);
    }
    if len == 0 {
        return Ok(None);
    }
    let mut buffer = vec![0u8; len as usize];
    // SAFETY: `buffer` is writable for exactly `len` bytes and `fd` is live.
    let read = unsafe {
        libc::fgetxattr(
            fd,
            SNAPSHOT_IDENTITY_XATTR.as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if read < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENODATA) {
            return Ok(None);
        }
        return Err(error);
    }
    buffer.truncate(read as usize);
    let Ok(text) = String::from_utf8(buffer) else {
        return Ok(None);
    };
    let Some(token) = text.strip_prefix(SNAPSHOT_IDENTITY_PREFIX) else {
        return Ok(None);
    };
    if token.len() != 32 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(None);
    }
    Ok(Some(text))
}

fn snapshot_identity_error(
    volume_id: &str,
    action: &str,
    path: &Path,
    error: &std::io::Error,
) -> ChvError {
    if error.raw_os_error() == Some(libc::EOPNOTSUPP) {
        ChvError::SnapshotUnsupportedBackend {
            volume_id: volume_id.to_string(),
            backend: "local".to_string(),
            reason: format!(
                "local snapshot artifact identity requires user.* extended attributes on the stord runtime filesystem ({action} {} failed: {error})",
                path.display()
            ),
        }
    } else {
        ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!(
                "{action} {}: {error}; local snapshot artifacts require user.* extended attributes on the stord runtime filesystem",
                path.display()
            ),
        }
    }
}

fn snapshot_quarantine_dir(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(SNAPSHOT_QUARANTINE_DIR)
}

/// Open the private quarantine directory without following a symlink, verify
/// it is owned by this service user, and enforce 0700 permissions.
fn open_snapshot_quarantine_dir(
    runtime_dir: &Path,
) -> Result<Option<(PathBuf, std::fs::File)>, ChvError> {
    let dir = snapshot_quarantine_dir(runtime_dir);
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&dir)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(ChvError::Conflict {
                resource: "snapshot quarantine".to_string(),
                id: dir.to_string_lossy().into_owned(),
            })
        }
        Err(error) => {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!(
                    "failed to open snapshot quarantine directory {}: {error}",
                    dir.display()
                ),
            })
        }
    };
    let metadata = file
        .metadata()
        .map_err(|error| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!(
                "failed to stat snapshot quarantine directory {}: {error}",
                dir.display()
            ),
        })?;
    // SAFETY: geteuid has no preconditions.
    let effective_uid = unsafe { libc::geteuid() };
    if !metadata.file_type().is_dir() || metadata.uid() != effective_uid {
        return Err(ChvError::Conflict {
            resource: "snapshot quarantine".to_string(),
            id: dir.to_string_lossy().into_owned(),
        });
    }
    // SAFETY: `file` is an open directory descriptor we own.
    if unsafe { libc::fchmod(file.as_raw_fd(), 0o700) } != 0 {
        let error = std::io::Error::last_os_error();
        return Err(ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!(
                "failed to restrict snapshot quarantine directory {}: {error}",
                dir.display()
            ),
        });
    }
    Ok(Some((dir, file)))
}

fn ensure_snapshot_quarantine_dir(
    runtime_dir: &Path,
) -> Result<(PathBuf, std::fs::File), ChvError> {
    if let Some(opened) = open_snapshot_quarantine_dir(runtime_dir)? {
        return Ok(opened);
    }
    let dir = snapshot_quarantine_dir(runtime_dir);
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!(
                    "failed to create snapshot quarantine directory {}: {error}",
                    dir.display()
                ),
            })
        }
    }
    open_snapshot_quarantine_dir(runtime_dir)?.ok_or_else(|| ChvError::BackendUnavailable {
        backend: "local".to_string(),
        reason: format!(
            "snapshot quarantine directory {} disappeared after creation",
            dir.display()
        ),
    })
}

/// Public wrapper for the local backend's atomic no-overwrite rename, reused
/// by chv-stord-core's streamed image publish path (#1208).
pub fn rename_noreplace_image(from: &Path, to: &Path) -> std::io::Result<()> {
    rename_noreplace(from, to)
}

/// Public wrapper over the local backend's fail-closed statfs capacity probe,
/// reused by chv-stord-core's streamed image headroom check (#1208).
pub fn available_bytes_for_directory(dir: &Path) -> Result<u64, ChvError> {
    LocalFileBackend::available_bytes(dir)
}

/// Atomic no-overwrite rename (`renameat2(RENAME_NOREPLACE)`), used to move a
/// mismatched quarantine entry back without ever replacing a newer canonical
/// snapshot created in the meantime.
fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    let from = CString::new(from.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "source path contains NUL")
    })?;
    let to = CString::new(to.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "destination path contains NUL",
        )
    })?;
    // SAFETY: both C strings are valid NUL-terminated paths and renameat2 does
    // not retain either pointer after returning.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn quarantine_entry_matches(
    dir_fd: RawFd,
    name: &CStr,
    expected: &std::fs::Metadata,
) -> std::io::Result<bool> {
    // SAFETY: zeroed `stat` is filled only on success by fstatat.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: dir_fd is an open directory, `name` is a valid C string, and
    // `stat` is a writable out-parameter.
    if unsafe { libc::fstatat(dir_fd, name.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((stat.st_mode & libc::S_IFMT) == libc::S_IFREG
        && stat.st_dev as u64 == expected.dev()
        && stat.st_ino as u64 == expected.ino())
}

fn unlink_quarantine_entry(dir_fd: RawFd, name: &CStr) -> std::io::Result<()> {
    // SAFETY: dir_fd is an open directory and `name` is a valid single-entry
    // C string. No directory fd is retained by the request.
    if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), 0) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn local_snapshot_path(
    runtime_dir: &std::path::Path,
    volume_id: &str,
    snapshot_name: &str,
) -> PathBuf {
    runtime_dir.join(format!("{volume_id}-{snapshot_name}.img"))
}

/// Open the canonical snapshot path without following a final-component
/// symlink and without blocking on a FIFO planted at that name.
fn open_local_snapshot(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
}

fn observe_local_snapshot(
    runtime_dir: &std::path::Path,
    volume_id: &str,
    snapshot_name: &str,
) -> Result<SnapshotObservation, ChvError> {
    let snap = local_snapshot_path(runtime_dir, volume_id, snapshot_name);
    let file = match open_local_snapshot(&snap) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SnapshotObservation {
                exists: false,
                identity: None,
            })
        }
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(ChvError::Conflict {
                resource: "snapshot".to_string(),
                id: snap.to_string_lossy().into_owned(),
            })
        }
        Err(e) => {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("failed to open snapshot {}: {e}", snap.display()),
            })
        }
    };
    let metadata = file.metadata().map_err(|e| ChvError::BackendUnavailable {
        backend: "local".to_string(),
        reason: format!("failed to stat snapshot {}: {e}", snap.display()),
    })?;
    if !metadata.file_type().is_file() {
        // A directory, FIFO, or device at the canonical snapshot path is not
        // a safe deletion target. Surface it as ambiguous so Core refuses.
        return Err(ChvError::Conflict {
            resource: "snapshot".to_string(),
            id: snap.to_string_lossy().into_owned(),
        });
    }
    let identity = read_snapshot_identity_fd(file.as_raw_fd()).map_err(|e| {
        snapshot_identity_error(volume_id, "failed to read snapshot identity", &snap, &e)
    })?;
    Ok(SnapshotObservation {
        exists: true,
        identity,
    })
}

/// Chunk size for the snapshot/clone copy loop. Each awaited read/write is
/// bounded to this many bytes so a dropped (cancelled) future can have at most
/// one chunk in flight, never a detached copy of the whole artifact.
const COPY_BUFFER_BYTES: usize = 1024 * 1024;

/// Test-only per-copy progress hooks keyed by the temp path. Keying by path
/// keeps parallel tests from observing each other's copies: the cancellation
/// test waits on its own counter, not a process-global one. No production build
/// includes this registry or the per-chunk yield.
#[cfg(test)]
static COPY_LOOP_HOOKS: std::sync::Mutex<
    Option<HashMap<PathBuf, Arc<std::sync::atomic::AtomicUsize>>>,
> = std::sync::Mutex::new(None);

#[cfg(test)]
fn register_copy_hook(part: &Path) -> Arc<std::sync::atomic::AtomicUsize> {
    let hook = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut hooks = COPY_LOOP_HOOKS.lock().expect("copy hook registry lock");
    hooks
        .get_or_insert_with(HashMap::new)
        .insert(part.to_path_buf(), Arc::clone(&hook));
    hook
}

#[cfg(test)]
fn unregister_copy_hook(part: &Path) {
    if let Ok(mut hooks) = COPY_LOOP_HOOKS.lock() {
        if let Some(hooks) = hooks.as_mut() {
            hooks.remove(part);
        }
    }
}

#[cfg(test)]
fn copy_loop_hook(part: &Path) -> Option<Arc<std::sync::atomic::AtomicUsize>> {
    let hooks = COPY_LOOP_HOOKS.lock().ok()?;
    hooks.as_ref()?.get(part).cloned()
}

/// Test-only rendezvous placed after verified-delete identity proof and
/// before the quarantine rename. It lets a test publish a replacement at the
/// canonical name in that exact window.
#[cfg(test)]
type DeleteVerifyHook = Arc<(std::sync::Barrier, std::sync::Barrier)>;

#[cfg(test)]
type DeleteVerifyHookMap = HashMap<PathBuf, DeleteVerifyHook>;

#[cfg(test)]
static DELETE_VERIFY_HOOKS: std::sync::Mutex<Option<DeleteVerifyHookMap>> =
    std::sync::Mutex::new(None);

/// Test-only set of canonical snapshot paths for which the next quarantine
/// unlink is forced to fail, proving the rollback restores the verified
/// artifact instead of reporting success with the snapshot missing.
#[cfg(test)]
static DELETE_UNLINK_FAILURE_HOOKS: std::sync::Mutex<Option<std::collections::HashSet<PathBuf>>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
fn register_delete_verify_hook(path: &Path, hook: DeleteVerifyHook) {
    let mut hooks = match DELETE_VERIFY_HOOKS.lock() {
        Ok(hooks) => hooks,
        Err(poisoned) => poisoned.into_inner(),
    };
    hooks
        .get_or_insert_with(HashMap::new)
        .insert(path.to_path_buf(), hook);
}

#[cfg(test)]
fn unregister_delete_verify_hook(path: &Path) {
    if let Ok(mut hooks) = DELETE_VERIFY_HOOKS.lock() {
        if let Some(hooks) = hooks.as_mut() {
            hooks.remove(path);
        }
    }
}

#[cfg(test)]
fn delete_verify_hook(path: &Path) -> Option<DeleteVerifyHook> {
    let hooks = DELETE_VERIFY_HOOKS.lock().ok()?;
    hooks.as_ref()?.get(path).cloned()
}

#[cfg(test)]
fn register_delete_unlink_failure_hook(path: &Path) {
    let mut hooks = match DELETE_UNLINK_FAILURE_HOOKS.lock() {
        Ok(hooks) => hooks,
        Err(poisoned) => poisoned.into_inner(),
    };
    hooks
        .get_or_insert_with(std::collections::HashSet::new)
        .insert(path.to_path_buf());
}

#[cfg(test)]
fn unregister_delete_unlink_failure_hook(path: &Path) {
    if let Ok(mut hooks) = DELETE_UNLINK_FAILURE_HOOKS.lock() {
        if let Some(hooks) = hooks.as_mut() {
            hooks.remove(path);
        }
    }
}

#[cfg(test)]
fn delete_unlink_failure_hook(path: &Path) -> bool {
    DELETE_UNLINK_FAILURE_HOOKS
        .lock()
        .ok()
        .and_then(|hooks| hooks.as_ref().map(|hooks| hooks.contains(path)))
        .unwrap_or(false)
}

/// `NFS_SUPER_MAGIC` from `linux/magic.h` (`0x6969`). A mount whose
/// `statfs().f_type` is not this value is not an NFS mount, regardless of
/// what its path looks like.
const NFS_SUPER_MAGIC: u32 = 0x6969;

/// The storage-profile contract's machine-readable code for an `nfs` write
/// refused because the export (or its quota) is full (contract §3.3). The
/// same bytes become the prefix of the refusal's reason string, so a recorded
/// observation never has to re-format the error to name its code.
const NFS_CAPACITY_EXHAUSTED_CODE: &str = "NFS_CAPACITY_EXHAUSTED";
const NFS_CAPACITY_EXHAUSTED_PREFIX: &str = "NFS_CAPACITY_EXHAUSTED: ";

/// How long a recorded capacity-degradation observation stays visible.
///
/// Ten minutes is deliberately longer than one refused operation and one
/// operator remediation cycle (free space, re-probe), yet bounded so a single
/// refusal cannot pin a volume `degraded` forever when no later `open` or
/// `health` probe converges it. It is not a durability bound: the observation
/// is process memory only and is lost on a stord restart (contract §3.3).
const DEGRADED_OBSERVATION_TTL_MS: u64 = 10 * 60 * 1000;

/// The one class gate for every class this backend implementation serves.
///
/// `local`, `local-file`, and `localdisk` are the historical spellings of
/// the local directory backend. `nfs` is a second *class name* served by the
/// same `LocalFileBackend`; it is never a synonym for `local` — an `nfs`
/// locator is additionally fenced against its expected export.
fn class_is_served_by_local_backend(class: &str) -> bool {
    matches!(class, "local" | "local-file" | "localdisk" | "nfs")
}

/// E07.5/#939: map a volume-create/open/receiving error that says the
/// filesystem is full or a quota is exhausted to a structured capacity refusal
/// instead of a generic backend/I/O failure. (The copy path has its own
/// `copy_capacity_error`, which also threads the operation kind and class.)
///
/// Both `ENOSPC` (filesystem full) and `EDQUOT` (project/user quota exhausted)
/// are resource-exhaustion conditions: retrying the same write cannot succeed
/// until capacity is freed. The interim `nfs` class carries the contract's
/// machine-readable `NFS_CAPACITY_EXHAUSTED` prefix (storage-profile contract
/// §5); every other class gets a generic capacity reason. Any other error
/// returns `None` so the caller keeps its existing class-specific mapping.
fn capacity_exhausted_error(
    class: &str,
    context: &str,
    error: &std::io::Error,
) -> Option<ChvError> {
    if !is_capacity_exhaustion(error) {
        return None;
    }
    let reason = if class == "nfs" {
        format!("{NFS_CAPACITY_EXHAUSTED_PREFIX}{context}: {error}")
    } else {
        format!("CAPACITY_EXHAUSTED: {context}: {error}")
    };
    Some(ChvError::ResourceExhausted { reason })
}

/// `ENOSPC` (filesystem full) and `EDQUOT` (project/user quota exhausted) are
/// resource-exhaustion conditions: retrying the same write cannot succeed
/// until capacity is freed. Shared by the open/create/receiving mapping above
/// and the copy-time mapping below.
fn is_capacity_exhaustion(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::StorageFull
        || error.kind() == std::io::ErrorKind::QuotaExceeded
        || matches!(error.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
}

/// The operation whose copy step ran out of capacity. The label is the
/// contract's operation name, so the reason reads `... for snapshot/clone/
/// restore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CopyOp {
    Snapshot,
    Clone,
    Restore,
}

impl CopyOp {
    fn label(self) -> &'static str {
        match self {
            CopyOp::Snapshot => "snapshot",
            CopyOp::Clone => "clone",
            CopyOp::Restore => "restore",
        }
    }
}

/// The operation kind and storage class of a copy step (#946). Threading both
/// lets a mid-copy capacity failure name the same contract refusal the
/// pre-copy check uses (`CLONE_CAPACITY`) and the `nfs` class's
/// `NFS_CAPACITY_EXHAUSTED` prefix, instead of the class-agnostic generic
/// `CAPACITY_EXHAUSTED` reason.
#[derive(Debug, Clone, Copy)]
struct CopyContext<'a> {
    op: CopyOp,
    volume_id: &'a str,
    class: &'a str,
}

impl<'a> CopyContext<'a> {
    fn new(op: CopyOp, volume_id: &'a str, class: &'a str) -> Self {
        Self {
            op,
            volume_id,
            class,
        }
    }

    #[cfg(test)]
    fn local(op: CopyOp, volume_id: &'a str) -> Self {
        Self::new(op, volume_id, "local")
    }

    fn label(self) -> &'static str {
        self.op.label()
    }
}

/// Map a capacity failure from one copy/publish step to the operation's
/// contract refusal. `nfs` and every non-clone operation stay
/// `ResourceExhausted`; a clone names `CloneCapacity` (the same refusal the
/// pre-copy check produces). Non-capacity errors return `None` so the caller
/// keeps its existing backend-unavailable mapping.
fn copy_capacity_error(
    ctx: CopyContext<'_>,
    context: &str,
    error: &std::io::Error,
) -> Option<ChvError> {
    if !is_capacity_exhaustion(error) {
        return None;
    }
    let step = format!("{context} for {}", ctx.label());
    if ctx.class == "nfs" {
        return Some(ChvError::ResourceExhausted {
            reason: format!("{NFS_CAPACITY_EXHAUSTED_PREFIX}{step}: {error}"),
        });
    }
    match ctx.op {
        CopyOp::Clone => Some(ChvError::CloneCapacity {
            volume_id: ctx.volume_id.to_string(),
            reason: format!("{step}: {error}"),
        }),
        _ => Some(ChvError::ResourceExhausted {
            reason: format!("CAPACITY_EXHAUSTED: {step}: {error}"),
        }),
    }
}

/// The reason of an `nfs` capacity refusal, borrowed from the `ChvError`
/// itself (#983). Recording the error's own bytes keeps the health
/// observation and the terminal journal entry byte-identical; matching the
/// contract prefix is what makes the observation provably the
/// `NFS_CAPACITY_EXHAUSTED` code and nothing else.
fn nfs_capacity_reason(error: &ChvError) -> Option<&str> {
    match error {
        ChvError::ResourceExhausted { reason }
            if reason.starts_with(NFS_CAPACITY_EXHAUSTED_PREFIX) =>
        {
            Some(reason)
        }
        _ => None,
    }
}

/// Per-volume degraded-health observation recorded when an `nfs` capacity
/// refusal is emitted (#983).
///
/// Keyed by volume, not by export: `GetVolumeHealth` is the only health
/// surface that exists today and it is per-volume, so a per-export key would
/// need new proto surface. The observation is in-memory and TTL-bounded by
/// [`DEGRADED_OBSERVATION_TTL_MS`]; a stord restart loses it (contract §3.3).
#[derive(Debug, Clone, PartialEq, Eq)]
struct DegradedObservation {
    /// The contract code (`NFS_CAPACITY_EXHAUSTED`).
    code: &'static str,
    /// The refusal's reason, verbatim. It already starts with
    /// [`NFS_CAPACITY_EXHAUSTED_PREFIX`], so it is exposed as `last_error`
    /// as-is instead of being re-prefixed.
    last_error: String,
    observed_unix_ms: u64,
}

impl DegradedObservation {
    fn is_fresh(&self, now_unix_ms: u64) -> bool {
        // A clock that moved backwards reads as fresh rather than expired;
        // a refusal must never be hidden by an NTP step.
        now_unix_ms.saturating_sub(self.observed_unix_ms) < DEGRADED_OBSERVATION_TTL_MS
    }
}

struct DirtyTracker {
    block_size: u64,
    volume_size: u64,
    bitmap: Vec<u8>,
}

/// A declared volume image format. It is read for every class (#984): the
/// `nfs` locator contract has always carried `image_type`, and a non-`nfs`
/// locator may now carry the same key. An absent non-`nfs` declaration means
/// autodetect; an absent `nfs` declaration defaults to `raw` (ADR-031 §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclaredImageType {
    Raw,
    Qcow2,
}

/// Fully validated class `nfs` locator. Every field is derived from explicit
/// locator options; nothing is guessed and no path defaults to `local`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NfsLocatorSpec {
    mount_path: PathBuf,
    expected_fsid: String,
    image_type: DeclaredImageType,
    migratable: bool,
    volume_path: PathBuf,
}

impl NfsLocatorSpec {
    /// Parse and validate the `nfs` locator contract (E07.2a).
    ///
    /// Required: `nfs_mount_path` (absolute, validated mount root) and
    /// `nfs_fsid` (the agent's 16-hex-char `f_fsid`). `image_type` defaults
    /// to `raw`; `migratable` defaults to `false`. `nfs_export_source` is
    /// accepted but used for messages only.
    fn parse(locator: &BackendLocator) -> Result<Self, ChvError> {
        let mount_path = normalized_absolute(
            Path::new(required_nfs_option(locator, "nfs_mount_path")?),
            "nfs_mount_path",
        )?;
        let expected_fsid = canonical_nfs_fsid(required_nfs_option(locator, "nfs_fsid")?)?;

        let image_type = match locator.options.get("image_type") {
            None => DeclaredImageType::Raw,
            Some(raw) => match raw.trim() {
                "raw" => DeclaredImageType::Raw,
                "qcow2" => DeclaredImageType::Qcow2,
                "" => {
                    return Err(ChvError::InvalidArgument {
                        field: "image_type".to_string(),
                        reason: "class nfs image_type must not be empty (use raw or qcow2)"
                            .to_string(),
                    });
                }
                other => {
                    return Err(ChvError::InvalidArgument {
                        field: "image_type".to_string(),
                        reason: format!(
                            "unrecognized image_type '{other}' (expected raw or qcow2)"
                        ),
                    });
                }
            },
        };

        let migratable = match locator.options.get("migratable") {
            None => false,
            Some(raw) => match raw.trim() {
                "true" => true,
                "false" => false,
                "" => {
                    return Err(ChvError::InvalidArgument {
                        field: "migratable".to_string(),
                        reason: "class nfs migratable must not be empty (use true or false)"
                            .to_string(),
                    });
                }
                other => {
                    return Err(ChvError::InvalidArgument {
                        field: "migratable".to_string(),
                        reason: format!(
                            "unrecognized migratable '{other}' (expected true or false)"
                        ),
                    });
                }
            },
        };

        // ADR-031 §3: a migratable disk can be opened by two hosts, so it
        // must be raw. qcow2 remains allowed for non-migratable volumes.
        // The `direct=true` requirement for migratable raw disks is a
        // control-plane VM-config preflight (E07.2b), not a stord rule.
        if migratable && image_type == DeclaredImageType::Qcow2 {
            return Err(ChvError::InvalidArgument {
                field: "image_type".to_string(),
                reason: "NFS_WRONG_IMAGE_TYPE: migratable nfs volumes must be raw; qcow2 cannot be opened by two hosts".to_string(),
            });
        }

        let volume_path = resolve_nfs_volume_path(&mount_path, &locator.locator)?;

        Ok(Self {
            mount_path,
            expected_fsid,
            image_type,
            migratable,
            volume_path,
        })
    }
}

/// Resolved export-witness location for a validated class `nfs` locator
/// (E07.3). The witness lives at `<mount_path>/.chv/leases`; `fsid` is the
/// normalized `f_fsid` the locator contract already validated, so callers
/// never re-parse paths or re-derive export identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NfsLeaseLocation {
    pub mount_path: PathBuf,
    pub directory: PathBuf,
    pub fsid: String,
}

/// Return the export witness directory (`<mount_path>/.chv/leases`) and the
/// normalized export fsid for a locator that passes the full `nfs` contract
/// (`NfsLocatorSpec::parse`). This is the only way stord derives the
/// witness location: the locator contract is not duplicated.
pub fn nfs_lease_directory(locator: &BackendLocator) -> Result<NfsLeaseLocation, ChvError> {
    let spec = NfsLocatorSpec::parse(locator)?;
    Ok(NfsLeaseLocation {
        directory: spec.mount_path.join(".chv").join("leases"),
        mount_path: spec.mount_path,
        fsid: spec.expected_fsid,
    })
}

/// The declared image format for an open (#984).
///
/// The `nfs` class has already validated `image_type` inside
/// [`NfsLocatorSpec::parse`] (including the `migratable` + qcow2 refusal), so
/// its parsed value is authoritative. Every other class reads the same
/// `locator.options["image_type"]` key through the shared
/// [`chv_hypervisor_api::resources::normalize_declared_image_type`] helper:
/// `None` means "no declaration" (today's autodetect), and an unknown token is
/// a typed refusal, never silently treated as raw.
fn declared_image_type_for_open(
    locator: &BackendLocator,
    nfs_spec: Option<&NfsLocatorSpec>,
) -> Result<Option<DeclaredImageType>, ChvError> {
    if let Some(spec) = nfs_spec {
        return Ok(Some(spec.image_type));
    }
    let Some(raw) = locator.options.get("image_type") else {
        return Ok(None);
    };
    match chv_hypervisor_api::resources::normalize_declared_image_type(raw.trim()) {
        Ok("raw") => Ok(Some(DeclaredImageType::Raw)),
        Ok("qcow2") => Ok(Some(DeclaredImageType::Qcow2)),
        Ok(other) => Err(ChvError::InvalidArgument {
            field: "image_type".to_string(),
            reason: format!("unrecognized normalized image_type '{other}' (expected raw or qcow2)"),
        }),
        Err(reason) => Err(ChvError::InvalidArgument {
            field: "image_type".to_string(),
            reason,
        }),
    }
}

/// Resolve a fully validated class `nfs` locator to its absolute backing path
/// under the export.
///
/// E08 uses this instead of duplicating locator parsing in `chv-stord-core`:
/// [`NfsLocatorSpec::parse`] runs the whole contract — required mount root and
/// fsid, absolute locator, `..` rejection, and component-wise containment
/// (symlinks included) — so an offline copy's temp path cannot escape the
/// export. The export *fence* (`statfs` fstype/fsid) is deliberately not run
/// here: the control plane's preflight is what establishes export health, and
/// the copy does not open the temp volume through [`StorageBackend::open`].
pub fn nfs_volume_path(locator: &BackendLocator) -> Result<PathBuf, ChvError> {
    Ok(NfsLocatorSpec::parse(locator)?.volume_path)
}

/// Re-run the export-identity fence for a class `nfs` locator.
///
/// [`nfs_volume_path`] parses and containment-checks the locator but
/// deliberately does not `statfs`; a caller that is about to *write* through
/// the mount (the offline copy, and the witness it writes) must also prove the
/// mount is still the expected NFS export. CP preflight cannot close this
/// window: it runs before the write and the export can be unmounted or
/// replaced in between. Runs on the blocking pool.
pub async fn verify_nfs_export_identity(locator: &BackendLocator) -> Result<(), ChvError> {
    let spec = NfsLocatorSpec::parse(locator)?;
    let mount = spec.mount_path;
    let expected_fsid = spec.expected_fsid;
    tokio::task::spawn_blocking(move || {
        verify_nfs_export_with(&mount, &expected_fsid, statfs_export)
    })
    .await
    .map_err(|error| ChvError::BackendUnavailable {
        backend: "nfs".to_string(),
        reason: format!("NFS_EXPORT_UNMOUNTED: statfs task failed: {error}"),
    })?
}

fn required_nfs_option<'a>(locator: &'a BackendLocator, key: &str) -> Result<&'a str, ChvError> {
    match locator.options.get(key).map(|value| value.trim()) {
        Some(value) if !value.is_empty() => Ok(value),
        _ => Err(ChvError::InvalidArgument {
            field: key.to_string(),
            reason: format!("class nfs requires a non-empty '{key}' option"),
        }),
    }
}

fn canonical_nfs_fsid(raw: &str) -> Result<String, ChvError> {
    if raw.len() != 16 || !raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ChvError::InvalidArgument {
            field: "nfs_fsid".to_string(),
            reason: format!(
                "expected 16 hex characters (the agent's zero-padded f_fsid form), got '{raw}'"
            ),
        });
    }
    Ok(raw.to_ascii_lowercase())
}

/// Normalize an absolute path and refuse `..` traversal. `field` names the
/// locator option in the resulting error.
fn normalized_absolute(path: &Path, field: &str) -> Result<PathBuf, ChvError> {
    if !path.is_absolute() {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: format!("must be an absolute path, got '{}'", path.display()),
        });
    }
    let mut normalized = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                return Err(ChvError::InvalidArgument {
                    field: field.to_string(),
                    reason: format!("must not contain '..': '{}'", path.display()),
                });
            }
            Component::Normal(part) => normalized.push(part),
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
        }
    }
    Ok(normalized)
}

/// Resolve an `nfs` locator inside its mount root, rejecting escape through
/// either `..` or a symlink.
///
/// Containment is component-wise against the canonicalized deepest existing
/// ancestor, so `/mnt/chv-shared-evil` never passes for `/mnt/chv-shared`
/// and an in-mount symlink that points outside is refused.
fn resolve_nfs_volume_path(mount_path: &Path, locator: &str) -> Result<PathBuf, ChvError> {
    let locator_path = normalized_absolute(Path::new(locator), "locator")?;
    // The mount root must already exist for a usable NFS mount; fall back to
    // the normalized path when it does not, so the export fence (not the
    // path helper) reports the unmounted export.
    let mount_root = std::fs::canonicalize(mount_path).unwrap_or_else(|_| mount_path.to_path_buf());
    let resolved = canonicalize_deepest_existing(&locator_path).map_err(|error| {
        ChvError::InvalidArgument {
            field: "locator".to_string(),
            reason: format!(
                "cannot resolve nfs locator '{}': {error}",
                locator_path.display()
            ),
        }
    })?;
    if !resolved.starts_with(&mount_root) {
        return Err(ChvError::InvalidArgument {
            field: "locator".to_string(),
            reason: format!(
                "nfs locator '{}' escapes nfs_mount_path '{}' (component-wise containment)",
                locator_path.display(),
                mount_root.display()
            ),
        });
    }
    Ok(resolved)
}

fn canonicalize_deepest_existing(path: &Path) -> std::io::Result<PathBuf> {
    let mut current = path;
    let mut remainder: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match std::fs::canonicalize(current) {
            Ok(mut resolved) => {
                for part in remainder.iter().rev() {
                    resolved.push(part);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let (Some(name), Some(parent)) = (current.file_name(), current.parent()) else {
                    return Err(error);
                };
                remainder.push(name.to_os_string());
                current = parent;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Verify that `mount` is the expected NFS export: `statfs().f_type` must be
/// `NFS_SUPER_MAGIC` and the canonical `f_fsid` hex must match exactly.
///
/// The injectable `statfs` keeps the decision logic testable without an NFS
/// server; production passes [`statfs_export`].
fn verify_nfs_export_with(
    mount: &Path,
    expected_fsid: &str,
    statfs: impl Fn(&Path) -> std::io::Result<(i64, u64)>,
) -> Result<(), ChvError> {
    let (f_type, fsid) = statfs(mount).map_err(|error| ChvError::BackendUnavailable {
        backend: "nfs".to_string(),
        reason: format!(
            "NFS_EXPORT_UNMOUNTED: statfs {} failed: {error}",
            mount.display()
        ),
    })?;

    // `f_type` is a signed `__fsword_t` (i64 on 64-bit, i32 on 32-bit Linux).
    // Filesystem magic numbers are 32-bit, so compare the low 32 bits.
    if f_type as u32 != NFS_SUPER_MAGIC {
        return Err(ChvError::BackendUnavailable {
            backend: "nfs".to_string(),
            reason: format!(
                "NFS_EXPORT_UNMOUNTED: {} is not an NFS mount (f_type = 0x{:x}); \
                 refusing to fall back to a plain directory",
                mount.display(),
                f_type as u32
            ),
        });
    }

    let actual_fsid = format!("{fsid:016x}");
    if actual_fsid != expected_fsid {
        return Err(ChvError::BackendUnavailable {
            backend: "nfs".to_string(),
            reason: format!(
                "NFS_EXPORT_IDENTITY_MISMATCH: expected fsid {expected_fsid} at {}, found {actual_fsid}",
                mount.display()
            ),
        });
    }
    Ok(())
}

/// Production `statfs` for the export fence. Returns the signed `f_type` and
/// the two `fsid_t` words concatenated into one `u64` in the same order the
/// agent uses, i.e. the canonical 16-character lowercase hex form.
fn statfs_export(mount: &Path) -> std::io::Result<(i64, u64)> {
    let c_path = CString::new(mount.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "mount path contains a NUL byte",
        )
    })?;

    // SAFETY: `statfs` writes into the zeroed `statfs` value only on success;
    // the path is a valid NUL-terminated C string for the call's duration.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a valid NUL-terminated path and `stat` is a
    // writable `statfs` out-parameter; the kernel fills it only on success.
    if unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error());
    }

    // `fsid_t` is `#[repr(C)] { __val: [c_int; 2] }` on Linux. Concatenating
    // the words preserves the agent's `format!("{:08x}{:08x}")` ordering.
    // SAFETY: Linux `fsid_t` is a two-`c_int` array and `stat` was
    // initialized by the successful `statfs` call above.
    let fsid_words: [i32; 2] = unsafe { std::mem::transmute(stat.f_fsid) };
    let fsid = ((fsid_words[0] as u32 as u64) << 32) | (fsid_words[1] as u32 as u64);
    Ok((stat.f_type as i64, fsid))
}

/// Owns an unpublished copy temporary and removes it on `Drop` unless it is
/// explicitly disarmed after the atomic rename.
///
/// #955/#956: a gRPC caller cancellation drops the server-side copy future at
/// an await point, so no error branch runs and an error-only cleanup is not
/// enough. This guard covers cancellation, early return, and panic unwind, and
/// is cheap by construction: `Drop` does a best-effort synchronous
/// `remove_file` and never fsyncs or spawns a task.
struct CopyTempGuard {
    path: PathBuf,
    armed: bool,
}

impl CopyTempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    /// Stop owning the path: the artifact has been published under its final
    /// name, so there is no temporary left to remove.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CopyTempGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            // The copy may have been cancelled before it created the temp.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            // Best-effort: never panic or fail the operation from `Drop`.
            Err(error) => {
                warn!(
                    path = %self.path.display(),
                    error = %error,
                    "failed to remove copy temporary"
                );
            }
        }
    }
}

/// Copy `source` into `temp`, then atomically publish it as `dest`.
///
/// #955/#956/#957: this is the one future-owned copy loop shared by the
/// snapshot/clone path (`copy_to_part`) and snapshot restore. `tokio::fs::copy`
/// detaches a blocking `std::fs::copy` on the blocking pool, so dropping the
/// request future does not stop it and can leave a full-size temporary orphan.
/// Dropping this future instead stops between one awaited chunk and the next.
///
/// `temp` is owned by a [`CopyTempGuard`] created immediately before the
/// synchronous temp create. No await separates them: tokio's async open is
/// itself a detached `spawn_blocking`, so cancelling while waiting for it could
/// let a detached open recreate the path after the guard unlinked it.
///
/// The sequence is: chunked copy -> flush -> apply the source's permission bits
/// via the open temp fd (`std::fs::copy` semantics) -> fsync -> close -> rename
/// (the commit point) -> disarm the guard -> best-effort parent-directory fsync.
/// A drop before the rename leaves only the guard-owned temp, which the guard
/// unlinks; a drop after it may publish a complete, fsynced artifact, never a
/// partial one.
async fn copy_file_cancellation_safe(
    ctx: CopyContext<'_>,
    source: &Path,
    temp: &Path,
    dest: &Path,
) -> Result<(), ChvError> {
    let source_file = tokio::fs::File::open(source)
        .await
        .map_err(|e| LocalFileBackend::copy_error(ctx, "failed to open copy source", &e))?;
    let source_permissions = source_file
        .metadata()
        .await
        .map_err(|e| LocalFileBackend::copy_error(ctx, "failed to read source metadata", &e))?
        .permissions();
    copy_file_cancellation_safe_with_source(ctx, source_file, source_permissions, temp, dest, false)
        .await
}

async fn copy_file_cancellation_safe_with_source(
    ctx: CopyContext<'_>,
    mut source_file: tokio::fs::File,
    source_permissions: std::fs::Permissions,
    temp: &Path,
    dest: &Path,
    nofollow_temp: bool,
) -> Result<(), ChvError> {
    // Open the temp synchronously and arm the guard immediately after a
    // successful open in this same poll; see the function docs for why no
    // await may separate them. The Core verified restore path creates the
    // temp exclusively with O_NOFOLLOW so a pre-existing file/hardlink is
    // never truncated and a symlink is refused instead of followed. A stale
    // regular temp left by a killed process is unlinked before the exclusive
    // retry; symlinks or other non-regular objects remain untouched and
    // refuse the restore.
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if nofollow_temp {
        options.create_new(true);
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    } else {
        options.create(true).truncate(true);
    }
    let std_temp = match options.open(temp) {
        Ok(file) => file,
        Err(error) if nofollow_temp && error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(temp).map_err(|inspect_error| {
                LocalFileBackend::copy_error(
                    ctx,
                    "failed to inspect existing copy temporary",
                    &inspect_error,
                )
            })?;
            if !metadata.file_type().is_file() {
                return Err(ChvError::Conflict {
                    resource: "copy temporary".to_string(),
                    id: temp.to_string_lossy().into_owned(),
                });
            }
            std::fs::remove_file(temp).map_err(|remove_error| {
                LocalFileBackend::copy_error(
                    ctx,
                    "failed to remove stale copy temporary",
                    &remove_error,
                )
            })?;
            options.open(temp).map_err(|retry_error| {
                LocalFileBackend::copy_error(ctx, "failed to create copy temporary", &retry_error)
            })?
        }
        Err(error) => {
            return Err(LocalFileBackend::copy_error(
                ctx,
                "failed to create copy temporary",
                &error,
            ))
        }
    };
    let mut temp_guard = CopyTempGuard::new(temp.to_path_buf());
    let mut temp_file = tokio::fs::File::from_std(std_temp);

    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    loop {
        let read = source_file
            .read(&mut buffer)
            .await
            .map_err(|e| LocalFileBackend::copy_error(ctx, "failed to read copy source", &e))?;
        if read == 0 {
            break;
        }
        temp_file
            .write_all(&buffer[..read])
            .await
            .map_err(|e| LocalFileBackend::copy_error(ctx, "failed to write copy", &e))?;
        // Test-only suspend point: guarantees a cancellation test can observe
        // its own partially copied temp without timing sleeps.
        #[cfg(test)]
        if let Some(hook) = copy_loop_hook(temp) {
            hook.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tokio::task::yield_now().await;
        }
    }
    // `tokio::fs::File` buffers writes and reports write errors from `flush`;
    // surface them before the fsync so ENOSPC/EDQUOT keep their #939
    // resource-exhausted classification.
    temp_file
        .flush()
        .await
        .map_err(|e| LocalFileBackend::copy_error(ctx, "failed to flush copy", &e))?;
    // Snapshots publish a per-creation identity before the rename commit point
    // so every canonical snapshot artifact carries an immutable, unique token
    // for Core-managed deletion fencing. Bind it BEFORE copying source
    // permissions: Linux requires write permission on the inode for a
    // `user.*` xattr write, and a read-only source mode (for example 0444)
    // would otherwise make fsetxattr fail with EACCES after fchmod.
    if matches!(ctx.op, CopyOp::Snapshot) {
        bind_snapshot_identity_fd(temp_file.as_raw_fd()).map_err(|error| {
            if error.raw_os_error() == Some(libc::EOPNOTSUPP) {
                ChvError::SnapshotUnsupportedBackend {
                    volume_id: ctx.volume_id.to_string(),
                    backend: "local".to_string(),
                    reason: format!(
                        "local snapshot artifact identity requires user.* extended attributes on the stord runtime filesystem ({} failed: {error})",
                        temp.display()
                    ),
                }
            } else {
                LocalFileBackend::copy_error(
                    ctx,
                    "failed to bind snapshot identity (local snapshots require user.* extended attributes on the stord runtime filesystem)",
                    &error,
                )
            }
        })?;
    }
    // Preserve `std::fs::copy` semantics: publish the source's mode, not the
    // umask-filtered default from OpenOptions. Apply it only after the data is
    // complete in the temp and before the durability barrier and publish, so a
    // failed/partial copy returns its ENOSPC/EDQUOT error before mutating the
    // temp's (or a symlinked target's) metadata. fchmod the open temp fd, so a
    // read-only source mode does not block the writes above and no path is
    // re-resolved.
    temp_file
        .set_permissions(source_permissions)
        .await
        .map_err(|e| LocalFileBackend::copy_error(ctx, "failed to set copy permissions", &e))?;
    temp_file
        .sync_all()
        .await
        .map_err(|e| LocalFileBackend::copy_error(ctx, "failed to fsync copy", &e))?;
    // Close the write handle before publishing; `rename` is still atomic.
    drop(temp_file);
    tokio::fs::rename(temp, dest)
        .await
        .map_err(|e| LocalFileBackend::copy_error(ctx, "failed to publish artifact", &e))?;
    // The rename is the publish point; from here the final name owns the
    // artifact and the temporary path must not be removed.
    temp_guard.disarm();
    // Best-effort directory fsync so the rename survives a crash.
    if let Some(parent) = dest.parent() {
        if let Ok(dir) = tokio::fs::File::open(parent).await {
            let _ = dir.sync_all().await;
        }
    }
    Ok(())
}

/// Sync the directory entry created for a fresh carrier so a later committed
/// stord claim cannot survive a crash while the carrier path is missing.
fn sync_carrier_parent(parent: &Path) -> std::io::Result<()> {
    std::fs::File::open(parent)?.sync_all()
}

/// Best-effort cleanup of a carrier this provisioning attempt created. A
/// failed durability barrier must not leave an exact-sized artifact behind
/// that pending-claim recovery could later mistake for a completed provision.
fn remove_created_carrier(path: &Path) {
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            warn!(
                path = %path.display(),
                error = %error,
                "failed to remove newly created carrier after provision durability failure"
            );
        }
    }
}

/// Create a new exclusive local carrier, set its size, sync the file data,
/// and sync the parent directory entry. Any failure after creation attempts
/// to remove the carrier before returning a typed error.
fn create_local_carrier_with<SyncFile, SyncParent>(
    path: &Path,
    size_bytes: u64,
    class: &str,
    sync_file: SyncFile,
    sync_parent: SyncParent,
) -> Result<(), ChvError>
where
    SyncFile: FnOnce(&std::fs::File) -> std::io::Result<()>,
    SyncParent: FnOnce(&Path) -> std::io::Result<()>,
{
    match std::fs::symlink_metadata(path) {
        Ok(_) => {
            return Err(ChvError::AlreadyExists {
                resource: "volume carrier".to_string(),
                id: path.to_string_lossy().into_owned(),
            });
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!(
                    "failed to inspect volume carrier {}: {error}",
                    path.display()
                ),
            });
        }
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|error| {
            capacity_exhausted_error(class, "failed to create parent directory", &error)
                .unwrap_or_else(|| ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to create parent directory: {error}"),
                })
        })?;
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                return ChvError::AlreadyExists {
                    resource: "volume carrier".to_string(),
                    id: path.to_string_lossy().into_owned(),
                };
            }
            capacity_exhausted_error(class, "failed to create volume file", &error).unwrap_or_else(
                || ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to create volume file: {error}"),
                },
            )
        })?;
    if let Err(error) = file.set_len(size_bytes) {
        drop(file);
        remove_created_carrier(path);
        return Err(
            capacity_exhausted_error(class, "failed to set volume file size", &error)
                .unwrap_or_else(|| ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to set volume file size: {error}"),
                }),
        );
    }
    if let Err(error) = sync_file(&file) {
        drop(file);
        remove_created_carrier(path);
        return Err(ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("failed to sync new volume file: {error}"),
        });
    }
    drop(file);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        if let Err(error) = sync_parent(parent) {
            remove_created_carrier(path);
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!(
                    "failed to sync volume carrier directory {}: {error}",
                    parent.display()
                ),
            });
        }
    }
    Ok(())
}

fn create_local_carrier(path: &Path, size_bytes: u64, class: &str) -> Result<(), ChvError> {
    create_local_carrier_with(
        path,
        size_bytes,
        class,
        |file| file.sync_all(),
        sync_carrier_parent,
    )
}

/// The injectable `statfs` seam: production is [`statfs_export`]; tests
/// replace it so the NFS fence decision can run against a plain directory.
type NfsStatfs = dyn Fn(&Path) -> std::io::Result<(i64, u64)> + Send + Sync;

pub struct LocalFileBackend {
    runtime_dir: PathBuf,
    dirty_trackers: Arc<RwLock<HashMap<String, DirtyTracker>>>,
    /// Storage class per open volume (#946), recorded by `open` and cleared by
    /// `destroy_impl`. The copy path is class-agnostic (it takes a handle), so
    /// this registry is how a mid-copy capacity failure names the `nfs`
    /// contract prefix instead of assuming `local`.
    volume_classes: Arc<RwLock<HashMap<String, String>>>,
    /// Per-volume capacity-degradation observations (#983), recorded when an
    /// `nfs` refusal emits `NFS_CAPACITY_EXHAUSTED` and cleared by a
    /// successful `open`/`health` probe or by `destroy_impl`. In-memory only:
    /// no migration, no durability across a stord restart.
    degraded_observations: Arc<RwLock<HashMap<String, DegradedObservation>>>,
    nfs_statfs: Arc<NfsStatfs>,
}

impl LocalFileBackend {
    pub fn new(runtime_dir: PathBuf) -> Self {
        Self {
            runtime_dir,
            dirty_trackers: Arc::new(RwLock::new(HashMap::new())),
            volume_classes: Arc::new(RwLock::new(HashMap::new())),
            degraded_observations: Arc::new(RwLock::new(HashMap::new())),
            nfs_statfs: Arc::new(statfs_export),
        }
    }

    /// The storage class recorded for an open volume, defaulting to `local`
    /// when the volume was never opened through this backend (the copy path's
    /// historic assumption).
    async fn volume_class(&self, volume_id: &str) -> String {
        self.volume_classes
            .read()
            .await
            .get(volume_id)
            .cloned()
            .unwrap_or_else(|| "local".to_string())
    }

    async fn record_volume_class(&self, volume_id: &str, class: &str) {
        self.volume_classes
            .write()
            .await
            .insert(volume_id.to_string(), class.to_string());
    }

    /// Record a degraded observation for a volume whose operation was refused
    /// for capacity (#983). The reason is the refusal's own string, never a
    /// re-formatting; `now` is a parameter so tests can advance the clock
    /// without sleeping.
    async fn record_degraded_at(&self, volume_id: &str, reason: &str, now_unix_ms: u64) {
        let mut observations = self.degraded_observations.write().await;
        // Drop expired entries so a long-lived process does not accumulate
        // observations for volumes that are no longer refusing.
        observations.retain(|_, observation| observation.is_fresh(now_unix_ms));
        observations.insert(
            volume_id.to_string(),
            DegradedObservation {
                code: NFS_CAPACITY_EXHAUSTED_CODE,
                last_error: reason.to_string(),
                observed_unix_ms: now_unix_ms,
            },
        );
    }

    async fn record_degraded(&self, volume_id: &str, reason: &str) {
        self.record_degraded_at(volume_id, reason, chv_common::now_unix_ms().max(0) as u64)
            .await;
    }

    /// Record the contract's degraded observation for a capacity refusal,
    /// but only for the `nfs` class and only when the refusal actually
    /// carries the `NFS_CAPACITY_EXHAUSTED` code. Every other class keeps its
    /// existing error and records nothing (the contract defines the
    /// export-health observation for `nfs` only).
    async fn record_capacity_refusal(&self, volume_id: &str, class: &str, error: &ChvError) {
        if class != "nfs" {
            return;
        }
        let Some(reason) = nfs_capacity_reason(error) else {
            return;
        };
        info!(
            volume_id,
            code = NFS_CAPACITY_EXHAUSTED_CODE,
            "recorded a degraded capacity observation"
        );
        self.record_degraded(volume_id, reason).await;
    }

    async fn clear_degraded(&self, volume_id: &str) {
        self.degraded_observations.write().await.remove(volume_id);
    }

    /// The freshest observation for a volume, if one is still within the TTL.
    async fn degraded_observation_at(
        &self,
        volume_id: &str,
        now_unix_ms: u64,
    ) -> Option<DegradedObservation> {
        self.degraded_observations
            .read()
            .await
            .get(volume_id)
            .filter(|observation| observation.is_fresh(now_unix_ms))
            .cloned()
    }

    async fn degraded_observation(&self, volume_id: &str) -> Option<DegradedObservation> {
        self.degraded_observation_at(volume_id, chv_common::now_unix_ms().max(0) as u64)
            .await
    }

    /// Test seam for the NFS export-identity fence. Production code must not
    /// call this: the real fence is the only thing standing between a
    /// mis-mounted export and a verified copy.
    #[doc(hidden)]
    pub fn with_nfs_statfs<F>(mut self, statfs: F) -> Self
    where
        F: Fn(&Path) -> std::io::Result<(i64, u64)> + Send + Sync + 'static,
    {
        self.nfs_statfs = Arc::new(statfs);
        self
    }

    fn resolve_path(&self, locator: &BackendLocator) -> PathBuf {
        if std::path::Path::new(&locator.locator).is_absolute() {
            PathBuf::from(&locator.locator)
        } else {
            self.runtime_dir.join(&locator.locator)
        }
    }

    fn resolve_optional_path(&self, path: &str) -> PathBuf {
        if std::path::Path::new(path).is_absolute() {
            PathBuf::from(path)
        } else {
            self.runtime_dir.join(path)
        }
    }

    /// Run the export-identity fence on the blocking pool, like every other
    /// filesystem operation in this backend.
    async fn verify_nfs_export(&self, mount: &Path, expected_fsid: &str) -> Result<(), ChvError> {
        let mount = mount.to_path_buf();
        let expected_fsid = expected_fsid.to_string();
        let statfs = self.nfs_statfs.clone();
        tokio::task::spawn_blocking(move || {
            verify_nfs_export_with(&mount, &expected_fsid, |path| statfs(path))
        })
        .await
        .map_err(|error| ChvError::BackendUnavailable {
            backend: "nfs".to_string(),
            reason: format!("NFS_EXPORT_UNMOUNTED: statfs task failed: {error}"),
        })?
    }

    /// Defense in depth: snapshot/clone names become path components in
    /// filenames like `{volume_id}-{snapshot_name}.img` (snapshots) and
    /// `{clone_id}.img` (clones, the carrier locator — #540); reject
    /// anything that is not a single safe component before building such
    /// a path.
    fn require_safe_name(name: &str, field: &str) -> Result<(), ChvError> {
        if !chv_common::is_safe_filesystem_id(name) {
            return Err(ChvError::InvalidArgument {
                field: field.to_string(),
                reason: format!("'{name}' is not a safe id (must be a single path component)"),
            });
        }
        Ok(())
    }

    fn parse_size_bytes(&self, locator: &BackendLocator) -> Result<u64, ChvError> {
        match locator.options.get("size_bytes") {
            Some(raw) => {
                let parsed = raw.parse::<u64>().map_err(|_| ChvError::InvalidArgument {
                    field: "size_bytes".to_string(),
                    reason: format!("invalid integer: {}", raw),
                })?;
                if parsed == 0 {
                    return Err(ChvError::InvalidArgument {
                        field: "size_bytes".to_string(),
                        reason: "size_bytes must be > 0".to_string(),
                    });
                }
                Ok(parsed)
            }
            None => Ok(DEFAULT_SPARSE_SIZE_BYTES),
        }
    }

    /// Delegate to the shared helper so the stord materialisation guard and
    /// the agent's legacy-create preflight cannot drift (#1005).
    fn detect_kind(path: &std::path::Path) -> String {
        chv_hypervisor_api::seed::detect_kind(path)
    }

    /// Delegate to the shared helper so the stord materialisation guard and
    /// the agent's legacy-create preflight cannot drift (#1005). See
    /// [`chv_hypervisor_api::seed::seed_materialized_len`] for the rule.
    fn seed_materialized_len(seed_path: &Path) -> Result<u64, ChvError> {
        chv_hypervisor_api::seed::seed_materialized_len(seed_path)
    }

    fn convert_qcow2_to_raw(path: &std::path::Path) -> Result<(), ChvError> {
        let raw_path = path.with_extension("img.raw");
        let status = std::process::Command::new("qemu-img")
            .args(["convert", "-f", "qcow2", "-O", "raw"])
            .arg(path)
            .arg(&raw_path)
            .status();
        match status {
            Ok(s) if s.success() => {
                std::fs::rename(&raw_path, path).map_err(|e| {
                    let _ = std::fs::remove_file(&raw_path);
                    ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!("failed to rename converted image: {}", e),
                    }
                })?;
                info!(path = %path.display(), "converted qcow2 seed image to raw");
                Ok(())
            }
            Ok(s) => {
                let _ = std::fs::remove_file(&raw_path);
                Err(ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("qemu-img convert failed with exit code {}", s),
                })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: "seed image is qcow2 but qemu-img is not installed; install qemu-utils or convert the image to raw".to_string(),
                })
            }
            Err(e) => {
                let _ = std::fs::remove_file(&raw_path);
                Err(ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to run qemu-img: {}", e),
                })
            }
        }
    }

    /// Resolve the filesystem path for a volume given its handle.
    /// Handle format: `"local-{volume_id}-{locator}"` where locator is a
    /// relative or absolute path.
    fn path_from_handle(&self, volume_id: &str, handle: &str) -> Result<PathBuf, ChvError> {
        let prefix = format!("local-{}-", volume_id);
        if !handle.starts_with(&prefix) {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("handle {} does not belong to this backend", handle),
            });
        }
        let locator_str = handle.strip_prefix(&prefix).unwrap_or(handle);
        let path = std::path::Path::new(locator_str);
        if path.is_absolute() {
            Ok(path.to_path_buf())
        } else {
            Ok(self.runtime_dir.join(path))
        }
    }

    /// Copy the volume's backing file to `dest_file` — the COMPLETE
    /// filename (a single safe component) resolved under this backend's
    /// runtime dir.
    ///
    /// #540: the clone caller passes the target's CARRIER locator
    /// `{clone_id}.img` — the same relative name every open path (the
    /// #513 create carrier's sized open, the post-#539 standalone
    /// attach's `{clone_id}.img` locator, the #522 destroy's DP4
    /// carrier) resolves against this runtime dir, so a cloned
    /// volume's data is reachable at attach and reclaimable at delete.
    /// The snapshot caller keeps the legacy
    /// `{volume_id}-{snapshot_name}.img` (the name `restore_snapshot`
    /// and `delete_snapshot` navigate); only the clone dest changed.
    // The statfs hook is injected so the shared-storage refusal can be pinned
    // without an NFS server (same seam as `verify_nfs_export_with`).
    async fn copy_volume(
        &self,
        ctx: CopyContext<'_>,
        handle: &str,
        dest_file: &str,
        qcow2_reason: &str,
        require_capacity: bool,
        statfs: fn(&Path) -> std::io::Result<(i64, u64)>,
    ) -> Result<(), ChvError> {
        let volume_id = ctx.volume_id;
        let op_label = ctx.label();
        Self::require_safe_name(dest_file, "dest_file")?;
        let prefix = format!("local-{}-", volume_id);
        if !handle.starts_with(&prefix) {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("handle {} does not belong to this backend", handle),
            });
        }

        let locator_str = handle.strip_prefix(&prefix).unwrap_or(handle);
        let path = std::path::Path::new(locator_str);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.runtime_dir.join(path)
        };

        let path_clone = path.clone();
        let qcow2_reason_owned = qcow2_reason.to_string();
        let (exists, kind) = tokio::task::spawn_blocking(move || {
            let exists = path_clone.exists();
            let kind = if exists {
                LocalFileBackend::detect_kind(&path_clone)
            } else {
                String::new()
            };
            (exists, kind)
        })
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error: {e}"),
        })?;

        if !exists {
            return Err(ChvError::NotFound {
                resource: "path".to_string(),
                id: path.to_string_lossy().to_string(),
            });
        }

        // #968: `copy_to_part` resolves the destination under this
        // backend's `runtime_dir`, so copying a volume that lives on a
        // shared-storage filesystem (the `nfs` class — an export mount)
        // would publish the artifact on the node's local root, starving VM
        // disks and leaving the artifact unreachable from another node.
        //
        // The class fact is the filesystem identity, not the path shape:
        // Core-managed local VM disks legitimately live at an absolute
        // `{vm_dir}/{volume_id}.img` outside `runtime_dir` (on a local
        // filesystem), while an NFS export may even be mounted *beneath*
        // `runtime_dir`. Shared-storage snapshot/clone destinations land
        // with E11; until then refuse deterministically before any copy
        // rather than consuming local capacity.
        let statfs_path = path.clone();
        let (f_type, _fsid) = tokio::task::spawn_blocking(move || statfs(&statfs_path))
            .await
            .map_err(|error| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("failed to inspect the source filesystem for {op_label}: {error}"),
            })?
            .map_err(|error| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("failed to inspect the source filesystem for {op_label}: {error}"),
            })?;
        if f_type as u32 == NFS_SUPER_MAGIC {
            return Err(ChvError::SnapshotUnsupportedBackend {
                volume_id: volume_id.to_string(),
                backend: "local".to_string(),
                reason: format!(
                    "{op_label} of a shared-storage volume (source is on an NFS export) is not \
                     supported: the artifact destination would be written under {}; \
                     shared-storage {op_label} destinations land with E11",
                    self.runtime_dir.display()
                ),
            });
        }

        if kind == "qcow2" {
            // E04 contract code, not an `InvalidArgument`: the backend
            // durably refuses the operation (HTTP 501/UNIMPLEMENTED through
            // the checked prepare seam), so the CP and the Core journal name
            // the capability gap instead of a malformed request.
            return Err(ChvError::SnapshotUnsupportedBackend {
                volume_id: volume_id.to_string(),
                backend: "local".to_string(),
                reason: qcow2_reason_owned,
            });
        }

        if require_capacity {
            let needed = tokio::fs::metadata(&path)
                .await
                .map_err(|e| ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to stat source for {}: {}", op_label, e),
                })?
                .len();
            let available = Self::available_bytes(&self.runtime_dir)?;
            if let Some(error) =
                Self::clone_capacity_refusal(volume_id, available, needed, op_label)
            {
                return Err(error);
            }
        }

        let dest = self.copy_to_part(&path, dest_file, ctx).await?;

        info!(
            volume_id,
            handle,
            path = %path.display(),
            dest = %dest.display(),
            "prepared local {}", op_label
        );
        Ok(())
    }

    /// Copy `source` into a sibling `.part` file and publish it as `dest_file`
    /// under the runtime dir, returning the final path.
    ///
    /// M5: never expose a final-named artifact until the copy is complete.
    /// Write the `.part` in the SAME directory (so the rename is atomic),
    /// fsync the data, then rename. A failure/crash leaves only a `.part` file
    /// that no open/restore path navigates, never a truncated final artifact.
    ///
    /// The copy loop, durability barrier, and publish all live in
    /// [`copy_file_cancellation_safe`], which owns the temp via
    /// [`CopyTempGuard`] and stops a dropped request future between chunks
    /// instead of detaching a full-size `std::fs::copy`.
    async fn copy_to_part(
        &self,
        source: &Path,
        dest_file: &str,
        ctx: CopyContext<'_>,
    ) -> Result<PathBuf, ChvError> {
        let dest = self.runtime_dir.join(dest_file);
        let part = self
            .runtime_dir
            .join(format!(".{}.{}.part", dest_file, std::process::id()));
        match copy_file_cancellation_safe(ctx, source, &part, &dest).await {
            Ok(()) => Ok(dest),
            Err(error) => {
                // #983: a copy/publish ENOSPC on the `nfs` class is the
                // contract's degraded health observation as well as the
                // `NFS_CAPACITY_EXHAUSTED` refusal. The error is returned
                // byte-identically.
                self.record_capacity_refusal(ctx.volume_id, ctx.class, &error)
                    .await;
                Err(error)
            }
        }
    }

    /// Map a failure from one step of the copy/publish pipeline. A full
    /// destination (`ENOSPC`) or an exhausted quota (`EDQUOT`) is a
    /// resource-exhaustion refusal (#939), never `BackendUnavailable`: the
    /// copy cannot succeed until capacity is freed (retry after remediation),
    /// so flattening it to `RUNTIME_UNAVAILABLE` misclassifies the cause.
    /// Every other I/O error keeps the existing backend-unavailable mapping.
    ///
    /// #946: the capacity refusal carries the operation kind and storage
    /// class — `CLONE_CAPACITY` for a clone, `NFS_CAPACITY_EXHAUSTED` for the
    /// `nfs` class — instead of the class-agnostic generic reason.
    fn copy_error(ctx: CopyContext<'_>, action: &str, error: &std::io::Error) -> ChvError {
        copy_capacity_error(ctx, action, error).unwrap_or_else(|| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("{action} for {}: {error}", ctx.label()),
        })
    }

    /// The capacity decision for a clone copy. Extracted so the producer can
    /// be tested without filling a real filesystem: `needed > available` is
    /// the typed `CLONE_CAPACITY` refusal, and equality (a copy that exactly
    /// fits) is allowed.
    fn clone_capacity_refusal(
        volume_id: &str,
        available: u64,
        needed: u64,
        op_label: &str,
    ) -> Option<ChvError> {
        (available < needed).then(|| ChvError::CloneCapacity {
            volume_id: volume_id.to_string(),
            reason: format!(
                "destination has {available} bytes available but the {} requires {needed}",
                op_label
            ),
        })
    }

    /// Available bytes on the filesystem that holds `dir` (the destination's
    /// capacity check for a clone). A `statfs` failure fails closed: we cannot
    /// prove the copy fits, so the operation is refused rather than starting a
    /// write that may exhaust the disk.
    fn available_bytes(dir: &std::path::Path) -> Result<u64, ChvError> {
        let c_path =
            CString::new(dir.as_os_str().as_bytes()).map_err(|_| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: "destination path contains a NUL byte".to_string(),
            })?;
        // SAFETY: `statfs` writes into the zeroed value only on success; the
        // path is a valid NUL-terminated C string for the call's duration.
        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: `c_path` is a valid NUL-terminated path and `stat` is a
        // writable `statfs` out-parameter; the kernel fills it only on success.
        if unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } != 0 {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!(
                    "destination capacity probe failed: {}",
                    std::io::Error::last_os_error()
                ),
            });
        }
        let block_size = stat.f_bsize.max(0) as u64;
        let available_blocks = stat.f_bavail as u64;
        Ok(block_size.saturating_mul(available_blocks))
    }

    /// The `nfs` destroy option contract. Every field the create carrier
    /// sends must be present, including `image_type`/`migratable` which do
    /// not change the path: a delete has no `VolumeMutationSpec` to fall
    /// back on, so absence is refused rather than defaulted.
    const NFS_DESTROY_OPTION_CONTRACT: [&'static str; 4] =
        ["nfs_mount_path", "nfs_fsid", "image_type", "migratable"];

    /// Resolve and fence an `nfs` destroy locator: the option contract is
    /// required, the locator must be absolute and contained in its mount
    /// (`NfsLocatorSpec::parse`), and the export must still be the one the
    /// agent probed.
    ///
    /// The fence is load-bearing on the delete path, not a copy of the open
    /// path's paranoia: without it, an unmounted mount path makes the
    /// absolute locator `NotFound`, the idempotent destroy would return
    /// `Ok`, and the real file would be orphaned on the export forever.
    async fn nfs_destroy_path_with(
        &self,
        locator: &BackendLocator,
        statfs: fn(&Path) -> std::io::Result<(i64, u64)>,
    ) -> Result<PathBuf, ChvError> {
        for key in Self::NFS_DESTROY_OPTION_CONTRACT {
            match locator.options.get(key).map(|value| value.trim()) {
                Some(value) if !value.is_empty() => {}
                _ => {
                    return Err(ChvError::InvalidArgument {
                        field: "nfs".to_string(),
                        reason: format!(
                            "class nfs destroy requires the export identity option contract \
                             (nfs_mount_path, nfs_fsid, image_type, migratable); \
                             missing or empty '{key}' — refusing to guess a path"
                        ),
                    });
                }
            }
        }
        let spec = NfsLocatorSpec::parse(locator)?;
        let mount = spec.mount_path.clone();
        let expected_fsid = spec.expected_fsid.clone();
        // The same fence `open` uses (mountpoint identity/fstype/fsid);
        // a mismatched or unmounted export must prevent the unlink.
        tokio::task::spawn_blocking(move || verify_nfs_export_with(&mount, &expected_fsid, statfs))
            .await
            .map_err(|error| ChvError::BackendUnavailable {
                backend: "nfs".to_string(),
                reason: format!("NFS_EXPORT_UNMOUNTED: statfs task failed: {error}"),
            })??;
        Ok(spec.volume_path)
    }

    /// `destroy`'s implementation, with the `nfs` export fence injectable
    /// so the decision logic is testable without an NFS server (the same
    /// pattern as [`verify_nfs_export_with`]).
    async fn destroy_impl(
        &self,
        volume_id: &str,
        locator: &BackendLocator,
        statfs: fn(&Path) -> std::io::Result<(i64, u64)>,
    ) -> Result<(), ChvError> {
        if !class_is_served_by_local_backend(&locator.backend_class) {
            return Err(ChvError::BackendUnavailable {
                backend: locator.backend_class.clone(),
                reason: format!(
                    "local backend does not serve class '{}' (serves local, local-file, localdisk, nfs)",
                    locator.backend_class
                ),
            });
        }
        let path = if locator.backend_class == "nfs" {
            self.nfs_destroy_path_with(locator, statfs).await?
        } else {
            self.resolve_path(locator)
        };
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {
                info!(volume_id, path = %path.display(), "destroyed local volume file");
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Idempotent (DP3): the backing store is already gone —
                // a replayed delete is a success, not an error.
                info!(
                    volume_id,
                    path = %path.display(),
                    "local volume file already absent; destroy is a no-op"
                );
            }
            Err(e) => {
                return Err(ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to destroy volume file: {}", e),
                });
            }
        }
        // #974: an interrupted/partial create or conversion at this exact
        // locator can leave publisher temp siblings (`{dest}.{pid}.part` is
        // actually `.{dest}.{pid}.part`) or the qcow2->raw conversion temp
        // (`{dest}.raw` via `with_extension("img.raw")`). Remove only those
        // exact-locator residues; an absent carrier above is still success.
        let cleanup_path = path.clone();
        let cleanup_volume_id = volume_id.to_string();
        tokio::task::spawn_blocking(move || -> Result<(), ChvError> {
            let volume_id = cleanup_volume_id.as_str();
            let dest_file = cleanup_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if dest_file.is_empty() {
                return Ok(());
            }
            let prefix = format!(".{dest_file}.");
            let directory = cleanup_path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let mut residues = Vec::new();
            match std::fs::read_dir(&directory) {
                Ok(entries) => {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        let name = name.to_string_lossy();
                        if name.starts_with(&prefix)
                            && name.ends_with(".part")
                            && entry
                                .file_type()
                                .map(|kind| kind.is_file())
                                .unwrap_or(false)
                        {
                            residues.push(entry.path());
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!(
                            "failed to scan volume directory {} for partial residue: {}",
                            directory.display(),
                            error
                        ),
                    });
                }
            }
            let convert_temp = cleanup_path.with_extension("img.raw");
            if convert_temp != cleanup_path {
                residues.push(convert_temp);
            }
            for residue in residues {
                match std::fs::remove_file(&residue) {
                    Ok(()) => {
                        info!(
                            volume_id,
                            path = %residue.display(),
                            "removed partial volume residue at the exact destroy locator"
                        );
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(ChvError::BackendUnavailable {
                            backend: "local".to_string(),
                            reason: format!(
                                "failed to remove partial volume residue {}: {}",
                                residue.display(),
                                error
                            ),
                        });
                    }
                }
            }
            Ok(())
        })
        .await
        .map_err(|error| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error while cleaning partial residue: {error}"),
        })??;
        // A destroy leaves no open handle behind by contract (stord
        // refuses while a session exists), but drop any dirty tracker
        // keyed on this volume's handle shape anyway so a stale tracker
        // can never outlive the backing file.
        let handle = format!("local-{}-{}", volume_id, locator.locator);
        self.dirty_trackers.write().await.remove(&handle);
        self.volume_classes.write().await.remove(volume_id);
        // #983: the volume no longer exists, so its degraded observation must
        // not outlive it (a reused id must not inherit a refusal).
        self.clear_degraded(volume_id).await;
        Ok(())
    }
}

#[async_trait]
impl StorageBackend for LocalFileBackend {
    /// Open (and, when the path is absent, provision) a local volume.
    ///
    /// Seeded provisioning refuses an explicitly sized request whose
    /// `size_bytes` is smaller than the seed's materialized length (raw
    /// on-disk length, or a qcow2 image's virtual size). The check runs
    /// before the parent/copy/temp/final file is created, so a refusal leaves
    /// no artifact and no stord session behind. A seed at or below the request
    /// is copied and grown to exactly `size_bytes`, which makes the artifact
    /// length equal the requested capacity for every accepted seeded volume;
    /// that is what keeps the CP's `volumes.capacity_bytes` truthful. (Returning
    /// the materialized size end-to-end is a separate follow-up; until then a
    /// request larger than its seed is materialized at exactly the request,
    /// never silently at the seed's larger size.) An open without an explicit
    /// `size_bytes` keeps the historical default-size behaviour.
    async fn open(
        &self,
        volume_id: &str,
        locator: &BackendLocator,
        _policy: &DevicePolicy,
    ) -> Result<VolumeExport, ChvError> {
        if !class_is_served_by_local_backend(&locator.backend_class) {
            return Err(ChvError::BackendUnavailable {
                backend: locator.backend_class.clone(),
                reason: format!(
                    "local backend does not serve class '{}' (serves local, local-file, localdisk, nfs)",
                    locator.backend_class
                ),
            });
        }

        // The `nfs` class is not a synonym for `local`: it must carry the
        // full locator contract and its export must still be the one the
        // agent probed. A plain directory (or a different export) must never
        // be opened as if it were the configured mount.
        let nfs_spec = if locator.backend_class == "nfs" {
            let spec = NfsLocatorSpec::parse(locator)?;
            self.verify_nfs_export(&spec.mount_path, &spec.expected_fsid)
                .await?;
            Some(spec)
        } else {
            None
        };

        // #984: every class may declare its format. Absent keeps the exact
        // historical autodetect; an unknown token is refused before any
        // filesystem side effect.
        let declared_image_type = declared_image_type_for_open(locator, nfs_spec.as_ref())?;

        let path = match &nfs_spec {
            Some(spec) => spec.volume_path.clone(),
            None => self.resolve_path(locator),
        };
        if let Some(spec) = &nfs_spec {
            info!(
                volume_id,
                path = %path.display(),
                mount = %spec.mount_path.display(),
                image_type = ?spec.image_type,
                migratable = spec.migratable,
                "opening nfs volume on the fenced export"
            );
        }
        info!(volume_id, path = %path.display(), "opening local volume");

        let path_exists_check = path.clone();
        let path_exists = tokio::task::spawn_blocking(move || path_exists_check.exists())
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("spawn_blocking join error: {e}"),
            })?;

        if !path_exists {
            // #984: a declared qcow2 is never materialised. stord has no
            // qcow2 writer, and creating a sparse `raw` file under a qcow2
            // declaration is exactly the silent-corruption path #961 made
            // fail loudly at Cloud Hypervisor. Refuse before creating a
            // parent directory, a seed copy, or a `.part`, so the volume
            // directory is untouched: provisioning must place a real qcow2
            // image at the locator first.
            if declared_image_type == Some(DeclaredImageType::Qcow2) {
                return Err(ChvError::InvalidArgument {
                    field: "image_type".to_string(),
                    reason: format!(
                        "declared image_type qcow2 has no existing file at {}; stord does not \
                         materialise a declared qcow2 volume (provision a real qcow2 image first)",
                        path.display()
                    ),
                });
            }
            // E08: a read-only consumer (the offline copy) must never create or
            // seed its source. A source that disappears between the caller's
            // metadata check and this open would otherwise be recreated as a
            // sparse file of zeros, copied, and "verified" against itself.
            if locator
                .options
                .get("create_if_missing")
                .is_some_and(|value| value.trim() == "false")
            {
                return Err(ChvError::NotFound {
                    resource: "volume file".to_string(),
                    id: path.display().to_string(),
                });
            }
            let size_bytes = self.parse_size_bytes(locator)?;
            // "No declared size" keeps today's historical default-size
            // behaviour, including for a seed larger than that default: the
            // refusal applies only to an explicit capacity request.
            let size_bytes_declared = locator.options.contains_key("size_bytes");
            let seed_from = locator
                .options
                .get("seed_from")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            let path_clone = path.clone();
            let volume_id_owned = volume_id.to_string();
            let class = locator.backend_class.clone();

            // Resolve seed path outside spawn_blocking (needs &self)
            let seed_path = seed_from
                .as_ref()
                .map(|seed| self.resolve_optional_path(seed));

            let materialised = tokio::task::spawn_blocking(move || {
                // Validate the seed BEFORE creating the parent directory or
                // copying anything. An undersized request must leave no
                // artifact (not even an empty parent for the local carrier)
                // and no `.part`/converted temp file behind.
                if let Some(ref seed_path) = seed_path {
                    if !seed_path.exists() {
                        return Err(ChvError::NotFound {
                            resource: "seed_source".to_string(),
                            id: seed_path.to_string_lossy().to_string(),
                        });
                    }
                    if size_bytes_declared {
                        let seed_len = LocalFileBackend::seed_materialized_len(seed_path)?;
                        if seed_len > size_bytes {
                            return Err(ChvError::InvalidArgument {
                                field: "size_bytes".to_string(),
                                reason: format!(
                                    "requested size_bytes {size_bytes} is smaller than the materialized seed image {seed_len} bytes ({}); refusing to materialize more than the recorded capacity",
                                    seed_path.display()
                                ),
                            });
                        }
                    }
                }

                if let Some(parent) = path_clone.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        capacity_exhausted_error(&class, "failed to create parent directory", &e)
                            .unwrap_or_else(|| ChvError::BackendUnavailable {
                                backend: "local".to_string(),
                                reason: format!("failed to create parent directory: {}", e),
                            })
                    })?;
                }

                match seed_path {
                    Some(seed_path) => {
                        std::fs::copy(&seed_path, &path_clone).map_err(|e| {
                            capacity_exhausted_error(&class, "failed to seed volume from image", &e)
                                .unwrap_or_else(|| ChvError::BackendUnavailable {
                                    backend: "local".to_string(),
                                    reason: format!("failed to seed volume from image: {}", e),
                                })
                        })?;

                        if LocalFileBackend::detect_kind(&path_clone) == "qcow2" {
                            info!(
                                volume_id = %volume_id_owned,
                                path = %path_clone.display(),
                                seed = %seed_path.display(),
                                "seed image is qcow2, converting to raw"
                            );
                            LocalFileBackend::convert_qcow2_to_raw(&path_clone)?;
                        }

                        let file = std::fs::File::options()
                            .write(true)
                            .open(&path_clone)
                            .map_err(|e| ChvError::BackendUnavailable {
                                backend: "local".to_string(),
                                reason: format!("failed to open seeded volume: {}", e),
                            })?;
                        if file.metadata().map(|m| m.len()).unwrap_or(0) < size_bytes {
                            file.set_len(size_bytes).map_err(|e| {
                                capacity_exhausted_error(
                                    &class,
                                    "failed to expand seeded volume",
                                    &e,
                                )
                                .unwrap_or_else(|| {
                                    ChvError::BackendUnavailable {
                                        backend: "local".to_string(),
                                        reason: format!("failed to expand seeded volume: {}", e),
                                    }
                                })
                            })?;
                        }
                        info!(
                            volume_id = %volume_id_owned,
                            path = %path_clone.display(),
                            seed = %seed_path.display(),
                            size_bytes,
                            "seeded local volume from image"
                        );
                    }
                    None => {
                        warn!(
                            volume_id = %volume_id_owned,
                            path = %path_clone.display(),
                            size_bytes,
                            "path does not exist yet; creating sparse raw volume"
                        );
                        let file = std::fs::File::create(&path_clone).map_err(|e| {
                            capacity_exhausted_error(&class, "failed to create volume file", &e)
                                .unwrap_or_else(|| ChvError::BackendUnavailable {
                                    backend: "local".to_string(),
                                    reason: format!("failed to create volume file: {}", e),
                                })
                        })?;
                        file.set_len(size_bytes).map_err(|e| {
                            capacity_exhausted_error(&class, "failed to set volume file size", &e)
                                .unwrap_or_else(|| ChvError::BackendUnavailable {
                                    backend: "local".to_string(),
                                    reason: format!("failed to set volume file size: {}", e),
                                })
                        })?;
                    }
                }
                Ok::<(), ChvError>(())
            })
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("spawn_blocking join error: {e}"),
            })?;
            // #983: materialisation is the create/open capacity-refusal site.
            // Recording happens here (outside the blocking closure) so the
            // refusal keeps its exact bytes and the `nfs` class gains the
            // contract's degraded health observation. Non-`nfs` classes
            // record nothing.
            if let Err(error) = materialised {
                self.record_capacity_refusal(volume_id, &locator.backend_class, &error)
                    .await;
                return Err(error);
            }
        }

        let path_clone = path.clone();
        let export_kind =
            tokio::task::spawn_blocking(move || LocalFileBackend::detect_kind(&path_clone))
                .await
                .map_err(|e| ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("spawn_blocking join error: {e}"),
                })?;
        // #984: a declared qcow2 must match the existing artifact's content.
        // The agent would otherwise hand Cloud Hypervisor `qcow2` for a raw
        // file (or vice versa). A declared `raw` keeps today's rules: a
        // qcow2 `seed_from` is converted by the materialisation step above,
        // and an already-existing qcow2-content file is still reported by
        // autodetect (the historical behaviour).
        if declared_image_type == Some(DeclaredImageType::Qcow2) && export_kind != "qcow2" {
            return Err(ChvError::InvalidArgument {
                field: "image_type".to_string(),
                reason: format!(
                    "declared image_type qcow2 but the existing file at {} is {export_kind}; \
                     a declared qcow2 volume must already contain a qcow2 image",
                    path.display()
                ),
            });
        }
        let attachment_handle = format!("local-{}-{}", volume_id, locator.locator);

        // Record the class so a later copy failure can name the operation's
        // contract prefix (#946). Cleared on destroy, not on close: a close
        // can precede the snapshot/clone copy of a detached volume.
        self.record_volume_class(volume_id, &locator.backend_class)
            .await;
        // #983: a successful open proves the volume can be materialised
        // again, so an earlier capacity-degradation observation for this
        // volume has converged. TTL expiry remains the bound for a volume
        // that is never opened again.
        self.clear_degraded(volume_id).await;

        Ok(VolumeExport {
            export_kind,
            export_path: path.to_string_lossy().to_string(),
            attachment_handle,
        })
    }

    /// Row 1: provision-only standalone local volume creation.
    ///
    /// This never creates a session, handle, or lease. It is deliberately
    /// stricter than legacy `open` create-on-open: the carrier locator must
    /// be the canonical relative `{volume_id}.img`, only `image_type` /
    /// `migratable` options are accepted, declared qcow2 is refused (stord
    /// has no qcow2 writer), and the carrier is created with
    /// `create_new` + `O_NOFOLLOW` so an existing file, directory, symlink, or
    /// concurrent winner is never overwritten or truncated.
    async fn provision(
        &self,
        volume_id: &str,
        locator: &BackendLocator,
        size_bytes: u64,
    ) -> Result<VolumeExport, ChvError> {
        if !matches!(
            locator.backend_class.as_str(),
            "local" | "local-file" | "localdisk"
        ) {
            return Err(ChvError::InvalidArgument {
                field: "backend_class".to_string(),
                reason: format!(
                    "local backend provision only qualifies local classes, got '{}'",
                    locator.backend_class
                ),
            });
        }
        Self::require_safe_name(volume_id, "volume_id")?;
        let expected_locator = format!("{volume_id}.img");
        if locator.locator != expected_locator {
            return Err(ChvError::InvalidArgument {
                field: "locator".to_string(),
                reason: format!(
                    "local volume provision requires the canonical carrier locator '{expected_locator}', got '{}'",
                    locator.locator
                ),
            });
        }
        for key in locator.options.keys() {
            if key.contains("nfs") {
                return Err(ChvError::InvalidArgument {
                    field: key.clone(),
                    reason: "local volume provision must not carry NFS export fields".to_string(),
                });
            }
            if !matches!(key.as_str(), "image_type" | "migratable") {
                return Err(ChvError::InvalidArgument {
                    field: key.clone(),
                    reason: format!(
                        "local volume provision does not accept option '{key}' (only image_type and migratable)"
                    ),
                });
            }
        }
        let declared = declared_image_type_for_open(locator, None)?;
        if declared == Some(DeclaredImageType::Qcow2) {
            return Err(ChvError::InvalidArgument {
                field: "image_type".to_string(),
                reason: format!(
                    "declared image_type qcow2 has no existing file at {}; stord does not materialise a declared qcow2 volume (provision a real qcow2 image first)",
                    locator.locator
                ),
            });
        }
        let migratable = match locator.options.get("migratable").map(|raw| raw.trim()) {
            None => false,
            Some("true") => true,
            Some("false") => false,
            Some("") | Some(_) => {
                return Err(ChvError::InvalidArgument {
                    field: "migratable".to_string(),
                    reason: "migratable must be 'true' or 'false'".to_string(),
                })
            }
        };
        if migratable && declared == Some(DeclaredImageType::Qcow2) {
            return Err(ChvError::InvalidArgument {
                field: "image_type".to_string(),
                reason: "a migratable volume must be raw; qcow2 cannot be shared".to_string(),
            });
        }
        if size_bytes == 0
            || size_bytes > chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64
            || i64::try_from(size_bytes).is_err()
        {
            return Err(ChvError::InvalidArgument {
                field: "size_bytes".to_string(),
                reason: format!(
                    "size_bytes must be between 1 and {} bytes",
                    chv_hypervisor_api::resources::MAX_VOLUME_BYTES
                ),
            });
        }

        let path = self.resolve_path(locator);
        let class = locator.backend_class.clone();
        let path_for_task = path.clone();
        tokio::task::spawn_blocking(move || {
            create_local_carrier(&path_for_task, size_bytes, &class)
        })
        .await
        .map_err(|error| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error: {error}"),
        })??;

        self.record_volume_class(volume_id, "local").await;
        self.clear_degraded(volume_id).await;
        info!(volume_id, path = %path.display(), size_bytes, "provisioned standalone local volume without a session");
        Ok(VolumeExport {
            export_kind: "raw".to_string(),
            export_path: path.to_string_lossy().to_string(),
            attachment_handle: format!("local-{}-{}", volume_id, locator.locator),
        })
    }

    fn supports_provision(&self, backend_class: &str) -> bool {
        matches!(backend_class, "local" | "local-file" | "localdisk")
    }

    async fn close(&self, volume_id: &str, handle: &str) -> Result<(), ChvError> {
        info!(volume_id, handle, "closing local volume");
        // The handle is gone once closed: drop its dirty tracker so closed
        // volumes cannot accumulate bitmaps.
        self.dirty_trackers.write().await.remove(handle);
        Ok(())
    }

    /// #522 (DP3/DP4): destroy the backing file at the CARRIER locator.
    ///
    /// The locator is the create carrier's relative `{volume_id}.img`
    /// (resolved against this backend's runtime dir exactly like
    /// `open`), so the destroy targets byte-identically what create
    /// provisioned. Idempotent by contract: an absent file (or a
    /// missing parent — the same `NotFound` errno) is `Ok(())`, never
    /// an error, so a replayed delete never manufactures a failure on
    /// the already-reclaimed artifact. The attach path's stray
    /// bare-`{volume_id}` file (#533) is deliberately NOT chased —
    /// folding it would hard-code the attach surface's bug into the
    /// reclaim contract.
    ///
    /// E07.2c: an `nfs` destroy requires the export identity options
    /// (mount path, fsid, image type, migratability) and the export fence
    /// runs before the unlink; every other class keeps this exact shape.
    async fn destroy(&self, volume_id: &str, locator: &BackendLocator) -> Result<(), ChvError> {
        self.destroy_impl(volume_id, locator, statfs_export).await
    }

    async fn attach(
        &self,
        volume_id: &str,
        handle: &str,
        vm_id: &str,
    ) -> Result<VolumeExport, ChvError> {
        let prefix = format!("local-{}-", volume_id);
        if !handle.starts_with(&prefix) {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("handle {} does not belong to this backend", handle),
            });
        }

        let locator_str = handle.strip_prefix(&prefix).unwrap_or(handle);
        let path = std::path::Path::new(locator_str);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.runtime_dir.join(path)
        };

        info!(volume_id, vm_id, handle, path = %path.display(), "attaching local volume");

        let path_clone = path.clone();
        let (exists, export_kind) = tokio::task::spawn_blocking(move || {
            let exists = path_clone.exists();
            let kind = LocalFileBackend::detect_kind(&path_clone);
            (exists, kind)
        })
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error: {e}"),
        })?;

        if !exists {
            warn!(volume_id, vm_id, handle, path = %path.display(), "path does not exist");
        }

        Ok(VolumeExport {
            export_kind,
            export_path: path.to_string_lossy().to_string(),
            attachment_handle: handle.to_string(),
        })
    }

    async fn detach(
        &self,
        volume_id: &str,
        handle: &str,
        ownership: chv_common::AttachmentOwnership,
        force: bool,
    ) -> Result<(), ChvError> {
        let vm_id = &ownership.vm_id;
        if vm_id.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "vm_id".to_string(),
                reason: "missing vm_id for detach".to_string(),
            });
        }
        let prefix = format!("local-{}-", volume_id);
        if !handle.starts_with(&prefix) {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("handle {} does not belong to this backend", handle),
            });
        }

        if force {
            warn!(volume_id, vm_id, handle, "force detaching local volume");
        } else {
            info!(volume_id, vm_id, handle, "detaching local volume");
        }

        Ok(())
    }

    async fn health(&self, volume_id: &str, handle: &str) -> Result<BackendHealth, ChvError> {
        // Derive expected path from handle: local-{volume_id}-{locator}
        let prefix = format!("local-{}-", volume_id);
        let path_str = if handle.starts_with(&prefix) {
            handle.strip_prefix(&prefix).unwrap_or(handle)
        } else {
            handle
        };
        let path = std::path::Path::new(path_str);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.runtime_dir.join(path)
        };

        let path_clone = path.clone();
        let exists = tokio::task::spawn_blocking(move || path_clone.exists())
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("spawn_blocking join error: {e}"),
            })?;

        let status = if exists { "healthy" } else { "unhealthy" };
        let last_error = if exists {
            String::new()
        } else {
            format!("path does not exist: {}", path.display())
        };
        if exists {
            // #983: a successful live-session probe converges a recorded
            // capacity degradation (the operator freed space and the export
            // is writable again).
            self.clear_degraded(volume_id).await;
        }
        Ok(BackendHealth {
            status: status.to_string(),
            backend_state: "open".to_string(),
            last_error,
        })
    }

    async fn degraded_health(&self, volume_id: &str) -> Option<BackendHealth> {
        // #983: only the `nfs` class records observations, so a fresh one is
        // by construction an `NFS_CAPACITY_EXHAUSTED` refusal. `last_error`
        // is the refusal's reason verbatim (it already starts with the
        // contract code), so `GetVolumeHealth` and the journal name the same
        // bytes. `degraded`, never `unavailable`: one refusal does not
        // disable the class.
        self.degraded_observation(volume_id)
            .await
            .map(|observation| BackendHealth {
                status: "degraded".to_string(),
                backend_state: "degraded".to_string(),
                last_error: observation.last_error,
            })
    }

    async fn resize(
        &self,
        volume_id: &str,
        handle: &str,
        new_size_bytes: u64,
    ) -> Result<(), ChvError> {
        let prefix = format!("local-{}-", volume_id);
        if !handle.starts_with(&prefix) {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("handle {} does not belong to this backend", handle),
            });
        }

        let locator_str = handle.strip_prefix(&prefix).unwrap_or(handle);
        let path = std::path::Path::new(locator_str);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.runtime_dir.join(path)
        };

        let path_clone = path.clone();
        let volume_id_owned = volume_id.to_string();
        let handle_owned = handle.to_string();
        tokio::task::spawn_blocking(move || {
            if !path_clone.exists() {
                warn!(
                    volume_id = %volume_id_owned,
                    handle = %handle_owned,
                    path = %path_clone.display(),
                    "resize called but path does not exist"
                );
                return Err(ChvError::NotFound {
                    resource: "path".to_string(),
                    id: path_clone.to_string_lossy().to_string(),
                });
            }

            let kind = LocalFileBackend::detect_kind(&path_clone);
            if kind == "qcow2" {
                let status = std::process::Command::new("qemu-img")
                    .args(["resize", "-f", "qcow2"])
                    .arg(&path_clone)
                    .arg(format!("{}", new_size_bytes))
                    .status();
                match status {
                    Ok(s) if s.success() => {
                        info!(
                            volume_id = %volume_id_owned,
                            handle = %handle_owned,
                            path = %path_clone.display(),
                            new_size_bytes,
                            "resized qcow2 volume"
                        );
                        return Ok(());
                    }
                    Ok(s) => {
                        return Err(ChvError::BackendUnavailable {
                            backend: "local".to_string(),
                            reason: format!("qemu-img resize failed with exit code {}", s),
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Err(ChvError::BackendUnavailable {
                            backend: "local".to_string(),
                            reason:
                                "qemu-img is not installed; install qemu-utils to resize qcow2 volumes"
                                    .to_string(),
                        });
                    }
                    Err(e) => {
                        return Err(ChvError::BackendUnavailable {
                            backend: "local".to_string(),
                            reason: format!("failed to run qemu-img: {}", e),
                        });
                    }
                }
            }

            let file = std::fs::File::options()
                .write(true)
                .open(&path_clone)
                .map_err(|e| ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to open file for resize: {}", e),
                })?;
            file.set_len(new_size_bytes)
                .map_err(|e| ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to resize file: {}", e),
                })?;

            info!(
                volume_id = %volume_id_owned,
                handle = %handle_owned,
                path = %path_clone.display(),
                new_size_bytes,
                "resized local volume"
            );
            Ok(())
        })
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error: {e}"),
        })??;

        // Keep dirty tracking consistent with the new size so that writes
        // into the grown region are both allowed and marked.
        if let Some(tracker) = self.dirty_trackers.write().await.get_mut(handle) {
            tracker.volume_size = new_size_bytes;
            let needed_bytes = new_size_bytes.div_ceil(tracker.block_size).div_ceil(8) as usize;
            if tracker.bitmap.len() < needed_bytes {
                tracker.bitmap.resize(needed_bytes, 0);
            }
        }

        Ok(())
    }

    /// Row 16: detached, session-free local raw growth-only resize.
    ///
    /// Validates the canonical `{volume_id}.img` carrier, local class,
    /// raw-only options, exact expected old size, and growth-only bound, then
    /// opens the carrier with `O_NOFOLLOW`, re-checks identity/size/magic on
    /// the opened descriptor, grows it, and fsyncs before returning. Never
    /// creates a session or handle.
    async fn resize_at_locator(
        &self,
        volume_id: &str,
        locator: &BackendLocator,
        expected_old_size_bytes: u64,
        new_size_bytes: u64,
    ) -> Result<(), ChvError> {
        if !matches!(
            locator.backend_class.as_str(),
            "local" | "local-file" | "localdisk"
        ) {
            return Err(ChvError::InvalidArgument {
                field: "backend_class".to_string(),
                reason: format!(
                    "local locator resize only qualifies local classes, got '{}'",
                    locator.backend_class
                ),
            });
        }
        Self::require_safe_name(volume_id, "volume_id")?;
        let expected_locator = format!("{volume_id}.img");
        if locator.locator != expected_locator {
            return Err(ChvError::InvalidArgument {
                field: "locator".to_string(),
                reason: format!(
                    "local locator resize requires the canonical carrier locator '{expected_locator}', got '{}'",
                    locator.locator
                ),
            });
        }
        for key in locator.options.keys() {
            if key.contains("nfs") {
                return Err(ChvError::InvalidArgument {
                    field: key.clone(),
                    reason: "local locator resize must not carry NFS export fields".to_string(),
                });
            }
            if !matches!(key.as_str(), "image_type" | "migratable") {
                return Err(ChvError::InvalidArgument {
                    field: key.clone(),
                    reason: format!(
                        "local locator resize does not accept option '{key}' (only image_type and migratable)"
                    ),
                });
            }
        }
        let declared = declared_image_type_for_open(locator, None)?;
        match declared {
            None | Some(DeclaredImageType::Raw) => {}
            Some(DeclaredImageType::Qcow2) => {
                return Err(ChvError::InvalidArgument {
                    field: "image_type".to_string(),
                    reason: "core-managed local locator resize only qualifies raw artifacts; qcow2 is unsupported"
                        .to_string(),
                });
            }
        }
        match locator.options.get("migratable").map(|raw| raw.trim()) {
            None | Some("true") | Some("false") => {}
            Some(_) => {
                return Err(ChvError::InvalidArgument {
                    field: "migratable".to_string(),
                    reason: "migratable must be 'true' or 'false'".to_string(),
                })
            }
        }
        let max = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64;
        if expected_old_size_bytes == 0 || new_size_bytes == 0 {
            return Err(ChvError::InvalidArgument {
                field: "size_bytes".to_string(),
                reason: "expected_old_size_bytes and new_size_bytes must be greater than zero"
                    .to_string(),
            });
        }
        if expected_old_size_bytes > max
            || new_size_bytes > max
            || i64::try_from(expected_old_size_bytes).is_err()
            || i64::try_from(new_size_bytes).is_err()
        {
            return Err(ChvError::InvalidArgument {
                field: "size_bytes".to_string(),
                reason: format!("resize sizes must be at most {max} bytes"),
            });
        }
        if new_size_bytes <= expected_old_size_bytes {
            return Err(ChvError::InvalidArgument {
                field: "new_size_bytes".to_string(),
                reason: "local locator resize is growth-only: new_size_bytes must be greater than expected_old_size_bytes"
                    .to_string(),
            });
        }

        let path = self.resolve_path(locator);
        let volume_id_owned = volume_id.to_string();
        let handle = format!("local-{}-{}", volume_id, locator.locator);
        tokio::task::spawn_blocking(move || -> Result<(), ChvError> {
            use std::io::{Read as _, Seek as _, SeekFrom};
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&path)
                .map_err(|error| {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        ChvError::NotFound {
                            resource: "path".to_string(),
                            id: path.to_string_lossy().to_string(),
                        }
                    } else if error.kind() == std::io::ErrorKind::InvalidInput
                        || error.raw_os_error() == Some(libc::ELOOP)
                    {
                        ChvError::InvalidArgument {
                            field: "locator".to_string(),
                            reason: format!(
                                "refusing to resize non-regular or symlink carrier {}",
                                path.display()
                            ),
                        }
                    } else {
                        ChvError::BackendUnavailable {
                            backend: "local".to_string(),
                            reason: format!("failed to open carrier {} for resize: {error}", path.display()),
                        }
                    }
                })?;
            let metadata = file.metadata().map_err(|error| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("failed to stat carrier {}: {error}", path.display()),
            })?;
            if !metadata.file_type().is_file() {
                return Err(ChvError::InvalidArgument {
                    field: "locator".to_string(),
                    reason: format!("carrier {} is not a regular file", path.display()),
                });
            }
            let actual_old = metadata.len();
            if actual_old != expected_old_size_bytes {
                return Err(ChvError::Conflict {
                    resource: "volume resize operation".to_string(),
                    id: format!(
                        "carrier {} has size {actual_old}, expected old size {expected_old_size_bytes}",
                        path.display()
                    ),
                });
            }
            let mut magic_reader = &file;
            magic_reader.seek(SeekFrom::Start(0)).map_err(|error| {
                ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to seek carrier {}: {error}", path.display()),
                }
            })?;
            let mut magic = [0u8; 4];
            let read_len = magic_reader.read(&mut magic).unwrap_or(0);
            if read_len == 4 && &magic == b"QFI\xfb" {
                return Err(ChvError::InvalidArgument {
                    field: "image_type".to_string(),
                    reason: format!(
                        "carrier {} is a qcow2 image; core-managed local resize qualifies raw artifacts only",
                        path.display()
                    ),
                });
            }
            file.set_len(new_size_bytes)
                .map_err(|error| ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to grow carrier {}: {error}", path.display()),
                })?;
            file.sync_all().map_err(|error| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("failed to sync resized carrier {}: {error}", path.display()),
            })?;
            drop(file);
            if let Some(parent) = path.parent() {
                let parent_file = std::fs::File::open(parent).map_err(|error| {
                    ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!(
                            "failed to open carrier directory {} for sync: {error}",
                            parent.display()
                        ),
                    }
                })?;
                parent_file.sync_all().map_err(|error| {
                    ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!(
                            "failed to sync carrier directory {}: {error}",
                            parent.display()
                        ),
                    }
                })?;
            }
            info!(
                volume_id = %volume_id_owned,
                path = %path.display(),
                expected_old_size_bytes,
                new_size_bytes,
                "resized detached local raw volume carrier"
            );
            Ok(())
        })
        .await
        .map_err(|error| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error: {error}"),
        })??;

        if let Some(tracker) = self.dirty_trackers.write().await.get_mut(&handle) {
            tracker.volume_size = new_size_bytes;
            let needed_bytes = new_size_bytes.div_ceil(tracker.block_size).div_ceil(8) as usize;
            if tracker.bitmap.len() < needed_bytes {
                tracker.bitmap.resize(needed_bytes, 0);
            }
        }
        self.record_volume_class(volume_id, "local").await;
        self.clear_degraded(volume_id).await;
        Ok(())
    }

    fn supports_locator_resize(&self, backend_class: &str) -> bool {
        matches!(backend_class, "local" | "local-file" | "localdisk")
    }

    fn supports_verified_snapshot_restore(&self) -> bool {
        true
    }

    fn serves_detached_local_carrier(&self) -> bool {
        // `local`/`local-file`/`localdisk` carriers are `{volume_id}.img`
        // under `runtime_dir`, so a detached standalone volume is resolvable
        // without a session.
        true
    }

    /// #990: stat the carrier and any in-flight `.{dest}.{pid}.part` sibling.
    ///
    /// Resolution is the open path's rule exactly (absolute locators verbatim,
    /// relative ones under `runtime_dir`). The probe is read-only by
    /// construction: it only calls `metadata` and `read_dir`; it never opens a
    /// write handle, creates, truncates, renames or unlinks. An absent carrier
    /// is a successful `exists=false`, while any other stat/scan failure is a
    /// typed backend error so the caller cannot mistake an unreachable
    /// filesystem for an absent artifact.
    async fn stat_artifact(
        &self,
        _volume_id: &str,
        locator: &BackendLocator,
    ) -> Result<ArtifactStat, ChvError> {
        let path = self.resolve_path(locator);
        let dest_file = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if dest_file.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "locator".to_string(),
                reason: "artifact stat locator has no file name".to_string(),
            });
        }
        let dir = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.runtime_dir.clone());

        tokio::task::spawn_blocking(move || {
            // Never follow a symlink here: the resize path opens the carrier
            // with O_NOFOLLOW, so a symlink must not be observable as a
            // "published" artifact (in particular during pending-claim
            // recovery, where it could otherwise prove a false exact size).
            let (exists, size_bytes) = match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_file() => (true, meta.len()),
                Ok(_) => (false, 0),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (false, 0),
                Err(error) => {
                    return Err(ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!("failed to stat artifact {}: {}", path.display(), error),
                    });
                }
            };

            // The publisher's temp name is `.{dest_file}.{pid}.part`. Match
            // the dest prefix and the `.part` suffix on a regular file in the
            // same directory; no other entry can be that in-flight publish.
            let prefix = format!(".{dest_file}.");
            let mut part_in_flight = false;
            match std::fs::read_dir(&dir) {
                Ok(entries) => {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        let name = name.to_string_lossy();
                        if !name.starts_with(&prefix) || !name.ends_with(".part") {
                            continue;
                        }
                        if entry
                            .file_type()
                            .map(|kind| kind.is_file())
                            .unwrap_or(false)
                        {
                            part_in_flight = true;
                            break;
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!(
                            "failed to scan artifact directory {}: {}",
                            dir.display(),
                            error
                        ),
                    });
                }
            }

            Ok(ArtifactStat {
                exists,
                part_in_flight,
                size_bytes,
            })
        })
        .await
        .map_err(|error| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error: {error}"),
        })?
    }

    fn supports_artifact_stat(&self, backend_class: &str) -> bool {
        // The local file backend serves the canonical local class and its
        // legacy aliases, whose carriers are runtime-dir-relative. `nfs` is
        // deliberately excluded: its carrier is an export path the control
        // plane does not record on the retained target row, so resolving
        // `{id}.img` under runtime_dir could report a false absence.
        matches!(backend_class, "" | "local" | "local-file" | "localdisk")
    }

    fn backend_id(&self) -> &'static str {
        "local"
    }

    async fn note_volume_class(&self, volume_id: &str, class: &str) {
        // #946: startup hydration and the idempotent-open shortcut skip
        // `open`, so they repopulate the registry through this hook.
        self.record_volume_class(volume_id, class).await;
    }

    async fn volume_class_hint(&self, volume_id: &str) -> Option<String> {
        // #1003: report only a class this backend actually served. Unlike
        // `volume_class`, this does not default to `local`, so an unknown
        // volume keeps the carrier-miss `NotFound` instead of being
        // mislabelled as a local-class capability answer.
        self.volume_classes
            .read()
            .await
            .get(volume_id)
            .filter(|class| !class.is_empty())
            .cloned()
    }

    async fn prepare_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        _ownership: chv_common::AttachmentOwnership,
        snapshot_name: &str,
    ) -> Result<(), ChvError> {
        Self::require_safe_name(snapshot_name, "snapshot_name")?;
        let class = self.volume_class(volume_id).await;
        self.copy_volume(
            CopyContext::new(CopyOp::Snapshot, volume_id, &class),
            handle,
            // Snapshots keep the legacy `{volume_id}-{name}.img` — the
            // name restore_snapshot/delete_snapshot navigate.
            &format!("{}-{}.img", volume_id, snapshot_name),
            "qcow2 snapshot not supported",
            false,
            statfs_export,
        )
        .await
    }

    async fn prepare_clone(
        &self,
        volume_id: &str,
        handle: &str,
        _ownership: chv_common::AttachmentOwnership,
        clone_name: &str,
    ) -> Result<(), ChvError> {
        // #540: `clone_name` is the TARGET volume's id (the agent's
        // clone handler threads `target_volume_id` as the clone name),
        // so the dest is the target's carrier locator `{clone_id}.img`
        // — the relative name create/attach/destroy all navigate.
        // Target ids are fresh per clone transaction (the #384
        // strict-insert transaction refuses a target id that already
        // has a volumes row, and a *materialized* volume row is never
        // deleted — #979 discards only a FIRST-dispatch clone refusal,
        // which cannot follow a publish; a re-dispatch may have
        // published on an earlier attempt and is retained), so the name
        // cannot collide with a live volume's carrier file.
        Self::require_safe_name(clone_name, "clone_name")?;
        let class = self.volume_class(volume_id).await;
        self.copy_volume(
            CopyContext::new(CopyOp::Clone, volume_id, &class),
            handle,
            &format!("{}.img", clone_name),
            "qcow2 clone not supported",
            true,
            statfs_export,
        )
        .await
    }

    async fn restore_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
    ) -> Result<(), ChvError> {
        let prefix = format!("local-{}-", volume_id);
        if !handle.starts_with(&prefix) {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("handle {} does not belong to this backend", handle),
            });
        }
        Self::require_safe_name(snapshot_name, "snapshot_name")?;

        let locator_str = handle.strip_prefix(&prefix).unwrap_or(handle);
        let path = std::path::Path::new(locator_str);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.runtime_dir.join(path)
        };

        let snap = self
            .runtime_dir
            .join(format!("{}-{}.img", volume_id, snapshot_name));

        let snap_clone = snap.clone();
        let snap_exists = tokio::task::spawn_blocking(move || snap_clone.exists())
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("spawn_blocking join error: {e}"),
            })?;
        if !snap_exists {
            return Err(ChvError::NotFound {
                resource: "snapshot".to_string(),
                id: snap.to_string_lossy().to_string(),
            });
        }

        // Restore to a temp file first, then atomic rename to avoid
        // corrupting the live volume if the copy fails mid-write.
        //
        // #957: this used `tokio::fs::copy`, which detaches a blocking
        // `std::fs::copy`; a cancelled restore kept copying and could leave a
        // full-size `*.restore-tmp` orphan. The shared future-owned helper
        // stops on drop and owns the temp through `CopyTempGuard`. ENOSPC and
        // EDQUOT now map through `copy_error` to `ResourceExhausted`, matching
        // snapshot/clone instead of the old `BackendUnavailable`.
        let restore_tmp = path.with_extension("img.restore-tmp");
        let class = self.volume_class(volume_id).await;
        let ctx = CopyContext::new(CopyOp::Restore, volume_id, &class);
        if let Err(error) = copy_file_cancellation_safe(ctx, &snap, &restore_tmp, &path).await {
            // #983: restore is the third copy path; record the same degraded
            // observation for an `nfs` capacity refusal.
            self.record_capacity_refusal(ctx.volume_id, ctx.class, &error)
                .await;
            return Err(error);
        }

        info!(
            volume_id,
            snapshot_name,
            path = %path.display(),
            "restored local snapshot"
        );
        Ok(())
    }

    async fn restore_snapshot_verified(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
        expected_identity: &str,
    ) -> Result<(), ChvError> {
        let prefix = format!("local-{}-", volume_id);
        if !handle.starts_with(&prefix) {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("handle {} does not belong to this backend", handle),
            });
        }
        Self::require_safe_name(volume_id, "volume_id")?;
        Self::require_safe_name(snapshot_name, "snapshot_name")?;
        if snapshot_name.len() > 255 {
            return Err(ChvError::InvalidArgument {
                field: "snapshot_name".to_string(),
                reason: "snapshot_name must be at most 255 bytes for verified restore".to_string(),
            });
        }
        if expected_identity.is_empty() {
            return Err(ChvError::Conflict {
                resource: "snapshot".to_string(),
                id: format!("{volume_id}/{snapshot_name}"),
            });
        }

        let locator_str = handle.strip_prefix(&prefix).unwrap_or(handle);
        let path = std::path::Path::new(locator_str);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.runtime_dir.join(path)
        };

        // The live carrier must already exist as a regular file. Refuse a
        // symlink or non-regular object at the destination path rather than
        // silently replacing it.
        match tokio::fs::symlink_metadata(&path).await {
            Ok(meta) if meta.file_type().is_file() => {}
            Ok(_) => {
                return Err(ChvError::Conflict {
                    resource: "volume carrier".to_string(),
                    id: path.to_string_lossy().into_owned(),
                })
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(ChvError::NotFound {
                    resource: "volume carrier".to_string(),
                    id: path.to_string_lossy().into_owned(),
                })
            }
            Err(error) => {
                return Err(ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to stat volume carrier {}: {error}", path.display()),
                })
            }
        }

        let snap = local_snapshot_path(&self.runtime_dir, volume_id, snapshot_name);
        let snap_for_open = snap.clone();
        let volume_id_owned = volume_id.to_string();
        let snapshot_name_owned = snapshot_name.to_string();
        let expected_identity_owned = expected_identity.to_string();
        // Open the canonical snapshot without following a final-component
        // symlink and prove its identity on the same descriptor the copy will
        // read, so a replacement published after verification cannot change
        // the bytes that are restored.
        let (source_file, source_permissions) = tokio::task::spawn_blocking(move || {
            let file = match open_local_snapshot(&snap_for_open) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Err(ChvError::NotFound {
                        resource: "snapshot".to_string(),
                        id: format!("{volume_id_owned}/{snapshot_name_owned}"),
                    })
                }
                Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                    return Err(ChvError::Conflict {
                        resource: "snapshot".to_string(),
                        id: format!("{volume_id_owned}/{snapshot_name_owned}"),
                    })
                }
                Err(error) => {
                    return Err(ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!(
                            "failed to open snapshot {}: {error}",
                            snap_for_open.display()
                        ),
                    })
                }
            };
            let metadata = file.metadata().map_err(|error| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!(
                    "failed to stat snapshot {}: {error}",
                    snap_for_open.display()
                ),
            })?;
            if !metadata.file_type().is_file() {
                return Err(ChvError::Conflict {
                    resource: "snapshot".to_string(),
                    id: format!("{volume_id_owned}/{snapshot_name_owned}"),
                });
            }
            let current_identity = read_snapshot_identity_fd(file.as_raw_fd()).map_err(|error| {
                snapshot_identity_error(
                    &volume_id_owned,
                    "failed to read snapshot identity",
                    &snap_for_open,
                    &error,
                )
            })?;
            if current_identity.is_none() || current_identity.as_deref() != Some(expected_identity_owned.as_str()) {
                return Err(ChvError::Conflict {
                    resource: "snapshot".to_string(),
                    id: format!(
                        "{volume_id_owned}/{snapshot_name_owned} artifact identity changed before restore"
                    ),
                });
            }
            let permissions = metadata.permissions();
            Ok((file, permissions))
        })
        .await
        .map_err(|error| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error: {error}"),
        })??;

        let restore_tmp = path.with_extension("img.restore-tmp");
        let class = self.volume_class(volume_id).await;
        let ctx = CopyContext::new(CopyOp::Restore, volume_id, &class);
        if let Err(error) = copy_file_cancellation_safe_with_source(
            ctx,
            tokio::fs::File::from_std(source_file),
            source_permissions,
            &restore_tmp,
            &path,
            true,
        )
        .await
        {
            self.record_capacity_refusal(ctx.volume_id, ctx.class, &error)
                .await;
            return Err(error);
        }

        info!(
            volume_id,
            snapshot_name,
            path = %path.display(),
            "restored verified local snapshot"
        );
        Ok(())
    }

    async fn delete_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
    ) -> Result<(), ChvError> {
        let prefix = format!("local-{}-", volume_id);
        if !handle.starts_with(&prefix) {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("handle {} does not belong to this backend", handle),
            });
        }
        Self::require_safe_name(snapshot_name, "snapshot_name")?;

        let snap = self
            .runtime_dir
            .join(format!("{}-{}.img", volume_id, snapshot_name));

        let snap_clone = snap.clone();
        let snap_exists = tokio::task::spawn_blocking(move || snap_clone.exists())
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("spawn_blocking join error: {e}"),
            })?;
        if snap_exists {
            tokio::fs::remove_file(&snap)
                .await
                .map_err(|e| ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to delete snapshot: {}", e),
                })?;
        }

        info!(
            volume_id,
            snapshot_name,
            path = %snap.display(),
            "deleted local snapshot"
        );
        Ok(())
    }

    async fn stat_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
    ) -> Result<bool, ChvError> {
        Ok(self
            .observe_snapshot(volume_id, handle, snapshot_name)
            .await?
            .exists)
    }

    async fn observe_snapshot(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
    ) -> Result<SnapshotObservation, ChvError> {
        let prefix = format!("local-{}-", volume_id);
        if !handle.starts_with(&prefix) {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("handle {} does not belong to this backend", handle),
            });
        }
        Self::require_safe_name(volume_id, "volume_id")?;
        Self::require_safe_name(snapshot_name, "snapshot_name")?;

        let runtime_dir = self.runtime_dir.clone();
        let volume_id = volume_id.to_string();
        let snapshot_name = snapshot_name.to_string();
        tokio::task::spawn_blocking(move || {
            observe_local_snapshot(&runtime_dir, &volume_id, &snapshot_name)
        })
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error: {e}"),
        })?
    }

    async fn delete_snapshot_verified(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
        expected_identity: &str,
    ) -> Result<(), ChvError> {
        let prefix = format!("local-{}-", volume_id);
        if !handle.starts_with(&prefix) {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("handle {} does not belong to this backend", handle),
            });
        }
        Self::require_safe_name(volume_id, "volume_id")?;
        Self::require_safe_name(snapshot_name, "snapshot_name")?;
        if expected_identity.is_empty() {
            return Err(ChvError::Conflict {
                resource: "snapshot".to_string(),
                id: format!("{volume_id}/{snapshot_name}"),
            });
        }

        let runtime_dir = self.runtime_dir.clone();
        let volume_id = volume_id.to_string();
        let snapshot_name = snapshot_name.to_string();
        let expected_identity = expected_identity.to_string();
        tokio::task::spawn_blocking(move || {
            let snap = local_snapshot_path(&runtime_dir, &volume_id, &snapshot_name);
            // Hold the opened object across the quarantine rename and unlink.
            // Comparing the quarantined path's dev/ino with this still-open
            // descriptor proves the renamed entry is the exact verified
            // inode; inode reuse cannot occur while the descriptor is open.
            let file = match open_local_snapshot(&snap) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(ChvError::NotFound {
                        resource: "snapshot".to_string(),
                        id: snap.to_string_lossy().into_owned(),
                    })
                }
                Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                    return Err(ChvError::Conflict {
                        resource: "snapshot".to_string(),
                        id: snap.to_string_lossy().into_owned(),
                    })
                }
                Err(e) => {
                    return Err(ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!("failed to open snapshot {}: {e}", snap.display()),
                    })
                }
            };
            let fd_meta = file.metadata().map_err(|e| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("failed to stat snapshot {}: {e}", snap.display()),
            })?;
            if !fd_meta.file_type().is_file() {
                return Err(ChvError::Conflict {
                    resource: "snapshot".to_string(),
                    id: snap.to_string_lossy().into_owned(),
                });
            }
            let current_identity = read_snapshot_identity_fd(file.as_raw_fd())
                .map_err(|e| snapshot_identity_error(&volume_id, "failed to read snapshot identity", &snap, &e))?;
            if current_identity.as_deref() != Some(expected_identity.as_str()) {
                return Err(ChvError::Conflict {
                    resource: "snapshot".to_string(),
                    id: format!(
                        "{volume_id}/{snapshot_name} artifact identity changed before delete"
                    ),
                });
            }

            #[cfg(test)]
            if let Some(hook) = delete_verify_hook(&snap) {
                hook.0.wait();
                hook.1.wait();
            }

            // Atomically move the canonical entry into the private quarantine
            // directory (no overwrite), open it without following symlinks,
            // and verify the moved inode is the opened/verified artifact. Only
            // then unlink through the quarantine directory fd. A replacement
            // published between verification and the rename is displaced and
            // restored without overwriting a newer canonical entry.
            let (quarantine_dir, quarantine_dir_file) =
                ensure_snapshot_quarantine_dir(&runtime_dir)?;
            let quarantine_name = format!("{}.tmp", uuid::Uuid::new_v4().simple());
            let quarantine = quarantine_dir.join(&quarantine_name);
            rename_noreplace(&snap, &quarantine).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    ChvError::NotFound {
                        resource: "snapshot".to_string(),
                        id: snap.to_string_lossy().into_owned(),
                    }
                } else if e.kind() == std::io::ErrorKind::AlreadyExists {
                    ChvError::Conflict {
                        resource: "snapshot".to_string(),
                        id: format!(
                            "{volume_id}/{snapshot_name} quarantine path {} already exists",
                            quarantine.display()
                        ),
                    }
                } else {
                    ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!("failed to quarantine snapshot {}: {e}", snap.display()),
                    }
                }
            })?;
            let moved_file = match open_local_snapshot(&quarantine) {
                Ok(file) => file,
                Err(e) => {
                    // Do not put an unverified object (for example a symlink
                    // planted in the private directory) back at the canonical
                    // name. Retain it for reconciliation and fail closed.
                    return Err(ChvError::Conflict {
                        resource: "snapshot".to_string(),
                        id: format!(
                            "{volume_id}/{snapshot_name} failed to verify quarantined artifact {} ({e}); entry retained",
                            quarantine.display()
                        ),
                    });
                }
            };
            let moved_meta = moved_file
                .metadata()
                .map_err(|e| ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!(
                        "failed to stat quarantined snapshot {}: {e}",
                        quarantine.display()
                    ),
                })?;
            if !moved_meta.file_type().is_file()
                || moved_meta.dev() != fd_meta.dev()
                || moved_meta.ino() != fd_meta.ino()
            {
                let restore = rename_noreplace(&quarantine, &snap);
                let disposition = match restore {
                    Ok(()) => "restored".to_string(),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        "retained; canonical path already exists".to_string()
                    }
                    Err(error) => format!("retained; restore failed: {error}"),
                };
                return Err(ChvError::Conflict {
                    resource: "snapshot".to_string(),
                    id: format!(
                        "{volume_id}/{snapshot_name} artifact changed during delete (quarantine {} {disposition})",
                        quarantine.display()
                    ),
                });
            }

            let quarantine_name_c = CString::new(quarantine_name.as_bytes()).map_err(|_| {
                ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: "quarantine file name contains NUL".to_string(),
                }
            })?;
            // Narrow the same-UID swap window: revalidate the directory entry
            // through the held directory fd immediately before unlinkat.
            match quarantine_entry_matches(
                quarantine_dir_file.as_raw_fd(),
                &quarantine_name_c,
                &fd_meta,
            ) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(ChvError::Conflict {
                        resource: "snapshot".to_string(),
                        id: format!(
                            "{volume_id}/{snapshot_name} quarantine entry {} changed before unlink",
                            quarantine.display()
                        ),
                    });
                }
                Err(error) => {
                    return Err(ChvError::Conflict {
                        resource: "snapshot".to_string(),
                        id: format!(
                            "{volume_id}/{snapshot_name} failed to revalidate quarantine entry {} ({error}); entry retained",
                            quarantine.display()
                        ),
                    });
                }
            }
            #[cfg(test)]
            let forced_unlink_failure = delete_unlink_failure_hook(&snap);
            #[cfg(not(test))]
            let forced_unlink_failure = false;
            let unlink_result = if forced_unlink_failure {
                Err(std::io::Error::from_raw_os_error(libc::EIO))
            } else {
                unlink_quarantine_entry(quarantine_dir_file.as_raw_fd(), &quarantine_name_c)
            };
            if let Err(error) = unlink_result {
                let restore = rename_noreplace(&quarantine, &snap);
                let disposition = match restore {
                    Ok(()) => "restored".to_string(),
                    Err(restore_error)
                        if restore_error.kind() == std::io::ErrorKind::AlreadyExists =>
                    {
                        "retained; canonical path already exists".to_string()
                    }
                    Err(restore_error) => format!("retained; restore failed: {restore_error}"),
                };
                return Err(ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!(
                        "failed to delete snapshot: {error} ({} {disposition})",
                        quarantine.display()
                    ),
                });
            }
            // Keep the verified objects alive across the unlink so the inode
            // cannot be reused before the directory entry is gone.
            drop(moved_file);
            drop(file);
            info!(
                volume_id,
                snapshot_name,
                path = %snap.display(),
                "deleted local snapshot with verified artifact identity"
            );
            Ok(())
        })
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error: {e}"),
        })?
    }

    async fn cleanup_snapshot_quarantine(
        &self,
        volume_id: &str,
        handle: &str,
        snapshot_name: &str,
        expected_identity: &str,
    ) -> Result<(), ChvError> {
        let prefix = format!("local-{}-", volume_id);
        if !handle.starts_with(&prefix) {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("handle {} does not belong to this backend", handle),
            });
        }
        Self::require_safe_name(volume_id, "volume_id")?;
        Self::require_safe_name(snapshot_name, "snapshot_name")?;
        if expected_identity.is_empty() {
            return Err(ChvError::Conflict {
                resource: "snapshot".to_string(),
                id: format!("{volume_id}/{snapshot_name}"),
            });
        }

        let runtime_dir = self.runtime_dir.clone();
        let volume_id = volume_id.to_string();
        let snapshot_name = snapshot_name.to_string();
        let expected_identity = expected_identity.to_string();
        tokio::task::spawn_blocking(move || {
            let Some((quarantine_dir, quarantine_dir_file)) =
                open_snapshot_quarantine_dir(&runtime_dir)?
            else {
                return Ok(());
            };
            let entries = std::fs::read_dir(&quarantine_dir).map_err(|error| {
                ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!(
                        "failed to list snapshot quarantine directory {}: {error}",
                        quarantine_dir.display()
                    ),
                }
            })?;
            for entry in entries {
                let entry = entry.map_err(|error| ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!(
                        "failed to read snapshot quarantine entry in {}: {error}",
                        quarantine_dir.display()
                    ),
                })?;
                let name = entry.file_name();
                let path = quarantine_dir.join(&name);
                let file = match open_local_snapshot(&path) {
                    Ok(file) => file,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::NotFound
                            || error.raw_os_error() == Some(libc::ELOOP) =>
                    {
                        continue
                    }
                    Err(error) => {
                        return Err(ChvError::BackendUnavailable {
                            backend: "local".to_string(),
                            reason: format!(
                                "failed to open quarantined snapshot {}: {error}",
                                path.display()
                            ),
                        })
                    }
                };
                let metadata = file
                    .metadata()
                    .map_err(|error| ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!(
                            "failed to stat quarantined snapshot {}: {error}",
                            path.display()
                        ),
                    })?;
                if !metadata.file_type().is_file() {
                    continue;
                }
                let identity = read_snapshot_identity_fd(file.as_raw_fd()).map_err(|error| {
                    snapshot_identity_error(
                        &volume_id,
                        "failed to read quarantined snapshot identity",
                        &path,
                        &error,
                    )
                })?;
                if identity.as_deref() != Some(expected_identity.as_str()) {
                    continue;
                }
                let name_c =
                    CString::new(name.as_bytes()).map_err(|_| ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!("quarantine entry {} contains NUL", path.display()),
                    })?;
                match quarantine_entry_matches(quarantine_dir_file.as_raw_fd(), &name_c, &metadata)
                {
                    Ok(true) => {}
                    Ok(false) | Err(_) => continue,
                }
                match unlink_quarantine_entry(quarantine_dir_file.as_raw_fd(), &name_c) {
                    Ok(()) => info!(
                        volume_id,
                        snapshot_name,
                        path = %path.display(),
                        "swept orphaned quarantined snapshot after verified delete replay"
                    ),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(ChvError::BackendUnavailable {
                            backend: "local".to_string(),
                            reason: format!(
                                "failed to remove quarantined snapshot {}: {error}",
                                path.display()
                            ),
                        })
                    }
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error: {e}"),
        })?
    }

    async fn set_device_policy(
        &self,
        volume_id: &str,
        handle: &str,
        _policy: &DevicePolicy,
    ) -> Result<(), ChvError> {
        let prefix = format!("local-{}-", volume_id);
        if !handle.starts_with(&prefix) {
            return Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("handle {} does not belong to this backend", handle),
            });
        }

        info!(
            volume_id,
            handle, "device policy accepted but not enforced by LocalFileBackend"
        );
        Ok(())
    }

    // --- Phase 2.1-2.2: Migration methods ---

    /// Initialize the dirty bitmap for an opened volume.
    ///
    /// **#394 R1:** this bitmap is stord-private state marked only by
    /// [`StorageBackend::write_block`] — it cannot observe guest/host
    /// writes that bypass stord, and in production nothing calls
    /// `write_block` on a *source* volume during migration. The dirty
    /// rounds driven by it are protocol machinery, not live-migration
    /// support; the sender's write canary
    /// ([`StorageBackend::write_canary_probe`]) is what rejects a
    /// concurrently-written source.
    ///
    /// The bitmap has one bit per 4 MiB block and starts all-clear. Reusing
    /// an existing tracker (idempotent re-open or trigger-time re-enable)
    /// updates its size bound and grows the bitmap in place, preserving the
    /// dirty bits. Volume sizes above
    /// [`MAX_DIRTY_TRACKING_VOLUME_SIZE_BYTES`] are rejected so the bitmap
    /// allocation stays bounded.
    async fn enable_dirty_tracking(
        &self,
        _volume_id: &str,
        handle: &str,
        volume_size_bytes: u64,
    ) -> Result<(), ChvError> {
        if volume_size_bytes > MAX_DIRTY_TRACKING_VOLUME_SIZE_BYTES {
            return Err(ChvError::InvalidArgument {
                field: "volume_size_bytes".to_string(),
                reason: format!(
                    "volume size {} exceeds dirty-tracking maximum {} bytes",
                    volume_size_bytes, MAX_DIRTY_TRACKING_VOLUME_SIZE_BYTES
                ),
            });
        }
        let mut map = self.dirty_trackers.write().await;
        match map.get_mut(handle) {
            Some(tracker) => {
                // Re-enable heals stale bounds from out-of-band resizes:
                // update the size and grow the bitmap in place, keeping
                // the dirty bits.
                tracker.volume_size = volume_size_bytes;
                let needed_bytes = volume_size_bytes
                    .div_ceil(DIRTY_TRACKING_BLOCK_SIZE)
                    .div_ceil(8) as usize;
                if tracker.bitmap.len() < needed_bytes {
                    tracker.bitmap.resize(needed_bytes, 0);
                }
            }
            None => {
                let bitmap_bytes = volume_size_bytes
                    .div_ceil(DIRTY_TRACKING_BLOCK_SIZE)
                    .div_ceil(8) as usize;
                map.insert(
                    handle.to_string(),
                    DirtyTracker {
                        block_size: DIRTY_TRACKING_BLOCK_SIZE,
                        volume_size: volume_size_bytes,
                        bitmap: vec![0u8; bitmap_bytes],
                    },
                );
            }
        }
        Ok(())
    }

    /// Atomically snapshot and clear the dirty bitmap under a single write lock.
    ///
    /// This prevents any window where a write could dirty a block between
    /// reading the bitmap and clearing it, which would lose that dirty
    /// information during migration sync rounds.
    async fn snapshot_and_clear_dirty_bitmap(
        &self,
        _volume_id: &str,
        handle: &str,
    ) -> Result<Vec<u8>, ChvError> {
        let mut map = self.dirty_trackers.write().await;
        match map.get_mut(handle) {
            Some(tracker) => {
                let snapshot = tracker.bitmap.clone();
                tracker.bitmap.iter_mut().for_each(|byte| *byte = 0);
                Ok(snapshot)
            }
            None => Err(ChvError::NotFound {
                resource: "dirty_tracker".to_string(),
                id: handle.to_string(),
            }),
        }
    }

    /// Write canary for the file-backed backend (#394, Option A): stat
    /// the backing file and report a [`WriteCanaryCapability::FileStat`]
    /// fingerprint.
    ///
    /// Every `write(2)` through *any* file descriptor — Cloud
    /// Hypervisor's included — updates a regular file's mtime/ctime, so
    /// the (mtime, ctime, size) triple is a reliable tripwire for
    /// *whether* the source was written during a migration. It says
    /// nothing about *where*, which is why the canary is an early
    /// failure signal layered in front of the #392 whole-volume
    /// finalize digest, not a replacement for it. `atime` is not
    /// sampled: the sender's own `read_block` reads would otherwise
    /// trip the canary on `relatime` mounts.
    async fn write_canary_probe(
        &self,
        volume_id: &str,
        handle: &str,
    ) -> Result<WriteCanaryFingerprint, ChvError> {
        let path = self.path_from_handle(volume_id, handle)?;
        tokio::task::spawn_blocking(move || {
            use std::os::unix::fs::MetadataExt;
            let md = std::fs::metadata(&path).map_err(|e| ChvError::Io {
                path: path.display().to_string(),
                source: e,
            })?;
            Ok(WriteCanaryFingerprint {
                capability: WriteCanaryCapability::FileStat,
                mtime_sec: md.mtime(),
                mtime_nsec: md.mtime_nsec(),
                ctime_sec: md.ctime(),
                ctime_nsec: md.ctime_nsec(),
                size: md.len(),
            })
        })
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("write_canary_probe task panicked: {}", e),
        })?
    }

    async fn read_block(
        &self,
        volume_id: &str,
        handle: &str,
        offset: u64,
        length: u64,
    ) -> Result<Vec<u8>, ChvError> {
        let path = self.path_from_handle(volume_id, handle)?;
        tokio::task::spawn_blocking(move || {
            let mut file = std::fs::File::open(&path).map_err(|e| ChvError::Io {
                path: path.display().to_string(),
                source: e,
            })?;
            file.seek(SeekFrom::Start(offset))
                .map_err(|e| ChvError::Io {
                    path: path.display().to_string(),
                    source: e,
                })?;
            let mut buf = vec![0u8; length as usize];
            file.read_exact(&mut buf).map_err(|e| ChvError::Io {
                path: path.display().to_string(),
                source: e,
            })?;
            Ok(buf)
        })
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("read_block task panicked: {}", e),
        })?
    }

    async fn write_block(
        &self,
        volume_id: &str,
        handle: &str,
        offset: u64,
        data: &[u8],
    ) -> Result<(), ChvError> {
        let path = self.path_from_handle(volume_id, handle)?;

        // When dirty tracking is enabled, reject out-of-range writes up
        // front: the bitmap is sized from the volume size, so a write past
        // the end could otherwise be silently dropped from the dirty bitmap
        // and lost during migration. The mark range is captured before the
        // write so the bitmap update below cannot run past the bitmap end.
        let mark_range = {
            let map = self.dirty_trackers.read().await;
            match map.get(handle) {
                Some(tracker) => {
                    let end =
                        validate_write_bounds(offset, data.len() as u64, tracker.volume_size)?;
                    Some((
                        offset / tracker.block_size,
                        end.div_ceil(tracker.block_size),
                    ))
                }
                None => None,
            }
        };

        let data_owned = data.to_vec();
        tokio::task::spawn_blocking(move || {
            let mut file = std::fs::File::options()
                .write(true)
                .open(&path)
                .map_err(|e| ChvError::Io {
                    path: path.display().to_string(),
                    source: e,
                })?;
            file.seek(SeekFrom::Start(offset))
                .map_err(|e| ChvError::Io {
                    path: path.display().to_string(),
                    source: e,
                })?;
            file.write_all(&data_owned).map_err(|e| ChvError::Io {
                path: path.display().to_string(),
                source: e,
            })?;
            Ok(())
        })
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("write_block task panicked: {}", e),
        })??;

        // Update dirty bitmap if tracking is enabled for this handle.
        if let Some((start_block, end_block)) = mark_range {
            let mut map = self.dirty_trackers.write().await;
            if let Some(tracker) = map.get_mut(handle) {
                for block in start_block..end_block {
                    let byte_idx = (block / 8) as usize;
                    let bit_idx = (block % 8) as u8;
                    tracker.bitmap[byte_idx] |= 1 << bit_idx;
                }
            }
        }

        Ok(())
    }

    /// E08 (D-E08-4): make the volume durable by fsyncing the backing file and
    /// then its parent directory.
    ///
    /// The directory fsync is what makes a subsequent `rename`/create durable
    /// on the export; without it a crash can lose the directory entry even
    /// though the file data reached the server. This is called once by the
    /// offline copy before digesting — never per [`Self::write_block`] chunk.
    async fn sync_volume(&self, volume_id: &str, handle: &str) -> Result<(), ChvError> {
        let path = self.path_from_handle(volume_id, handle)?;
        tokio::task::spawn_blocking(move || {
            let file = std::fs::File::open(&path).map_err(|e| ChvError::Io {
                path: path.display().to_string(),
                source: e,
            })?;
            file.sync_all().map_err(|e| ChvError::Io {
                path: path.display().to_string(),
                source: e,
            })?;
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .ok_or_else(|| ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("volume path '{}' has no parent directory", path.display()),
                })?;
            let directory = std::fs::File::open(parent).map_err(|e| ChvError::Io {
                path: parent.display().to_string(),
                source: e,
            })?;
            directory.sync_all().map_err(|e| ChvError::Io {
                path: parent.display().to_string(),
                source: e,
            })?;
            Ok(())
        })
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("sync_volume task panicked: {}", e),
        })?
    }

    async fn verify_export(&self, locator: &BackendLocator) -> Result<(), ChvError> {
        if locator.backend_class != "nfs" {
            return Ok(());
        }
        let spec = NfsLocatorSpec::parse(locator)?;
        self.verify_nfs_export(&spec.mount_path, &spec.expected_fsid)
            .await
    }

    async fn volume_size(&self, volume_id: &str, handle: &str) -> Result<u64, ChvError> {
        let path = self.path_from_handle(volume_id, handle)?;
        let path_clone = path.clone();
        tokio::task::spawn_blocking(move || {
            std::fs::metadata(&path_clone)
                .map(|m| m.len())
                .map_err(|e| ChvError::Io {
                    path: path_clone.display().to_string(),
                    source: e,
                })
        })
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error: {e}"),
        })?
    }

    async fn create_receiving_volume(
        &self,
        volume_id: &str,
        size_bytes: u64,
        format: &str,
    ) -> Result<VolumeExport, ChvError> {
        if size_bytes == 0 {
            return Err(ChvError::InvalidArgument {
                field: "size_bytes".to_string(),
                reason: "size_bytes must be > 0".to_string(),
            });
        }

        // Defense in depth: the receiving filename is built from a
        // caller-supplied volume_id. The migration gRPC boundary already
        // validates ids, but the backend never trusts caller input when
        // constructing a path under runtime_dir.
        if !chv_common::is_safe_filesystem_id(volume_id) {
            return Err(ChvError::InvalidArgument {
                field: "volume_id".to_string(),
                reason: format!("unsafe volume_id '{volume_id}': must be a single path component"),
            });
        }
        let filename = format!("{}.img", volume_id);
        let dest = self.runtime_dir.join(&filename);

        // Canonical containment: resolve runtime_dir (which must exist to
        // receive a volume) and verify the destination still lands inside it.
        // Fail closed on any resolution error.
        let runtime_canonical =
            std::fs::canonicalize(&self.runtime_dir).map_err(|e| ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!("cannot resolve runtime_dir for receiving volume: {}", e),
            })?;
        let dest_canonical = runtime_canonical.join(&filename);
        if !dest_canonical.starts_with(&runtime_canonical) {
            return Err(ChvError::AccessDenied {
                resource: volume_id.to_string(),
                reason: format!(
                    "receiving volume path '{}' escapes runtime_dir",
                    dest.display()
                ),
            });
        }

        let dest_clone = dest.clone();
        tokio::task::spawn_blocking(move || -> Result<(), ChvError> {
            // create_new so an existing path fails instead of being silently
            // truncated: receiving volumes are written by migration streams
            // and must never clobber a live volume file.
            let file = match std::fs::File::options()
                .write(true)
                .create_new(true)
                .open(&dest_clone)
            {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(ChvError::InvalidArgument {
                        field: "volume_id".to_string(),
                        reason: format!(
                            "receiving volume already exists, refusing to truncate it: {}",
                            dest_clone.display()
                        ),
                    });
                }
                Err(e) => {
                    return Err(capacity_exhausted_error(
                        "",
                        "failed to create receiving volume",
                        &e,
                    )
                    .unwrap_or_else(|| ChvError::Io {
                        path: dest_clone.display().to_string(),
                        source: e,
                    }));
                }
            };
            if let Err(e) = file.set_len(size_bytes) {
                drop(file);
                // `create_new` proved this path did not exist and the file
                // descriptor is ours; remove the half-created carrier before
                // returning so a failed create cannot leave a partial volume
                // that blocks retries or confuses restart recovery.
                let cleanup = std::fs::remove_file(&dest_clone);
                if let Err(cleanup_error) = cleanup {
                    if cleanup_error.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(
                            path = %dest_clone.display(),
                            error = %cleanup_error,
                            "failed to remove partially created receiving volume after set_len failure"
                        );
                    }
                }
                return Err(
                    capacity_exhausted_error("", "failed to size receiving volume", &e)
                        .unwrap_or_else(|| ChvError::Io {
                            path: dest_clone.display().to_string(),
                            source: e,
                        }),
                );
            }
            Ok(())
        })
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("spawn_blocking join error: {e}"),
        })??;
        let handle = format!("local-{}-{}", volume_id, filename);
        info!(volume_id, size_bytes, format, path = %dest.display(), "created receiving volume");
        Ok(VolumeExport {
            export_kind: format.to_string(),
            export_path: dest.to_string_lossy().to_string(),
            attachment_handle: handle,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Sorted, deduplicated entries under `dir`. Refusal tests use this (not a
    /// single-path existence check) so a leaked `.part`, a qcow2 `.raw`
    /// conversion temp, or any other stray artifact fails the assertion.
    fn dir_entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// Create a file carrying a valid per-creation snapshot identity token,
    /// as `prepare_snapshot` publishes it.
    fn write_token_snapshot(path: &Path, bytes: &[u8]) -> String {
        let mut file = std::fs::File::create(path).unwrap();
        file.write_all(bytes).unwrap();
        let identity = bind_snapshot_identity_fd(file.as_raw_fd()).unwrap();
        file.sync_all().unwrap();
        identity
    }

    /// E07.5/#939: the capacity mapping is one helper for every class.
    /// `ENOSPC` and `EDQUOT` are both resource exhaustion whether they arrive
    /// as a typed `ErrorKind` or a raw OS error; `nfs` gets the contract's
    /// prefix, other classes a generic reason, and every other error stays
    /// with the caller's mapping.
    #[test]
    fn capacity_exhausted_error_maps_enospc_and_edquot_per_class() {
        for enospc in [
            std::io::Error::from_raw_os_error(libc::ENOSPC),
            std::io::Error::from(std::io::ErrorKind::StorageFull),
            std::io::Error::from_raw_os_error(libc::EDQUOT),
            std::io::Error::from(std::io::ErrorKind::QuotaExceeded),
        ] {
            let nfs = capacity_exhausted_error("nfs", "failed to create volume file", &enospc)
                .expect("ENOSPC on nfs must map to a capacity refusal");
            assert!(matches!(nfs, ChvError::ResourceExhausted { .. }));
            let message = nfs.to_string();
            assert!(
                message.contains("NFS_CAPACITY_EXHAUSTED:"),
                "nfs must carry the contract prefix: {message}"
            );
            assert!(message.contains("failed to create volume file"));

            let local = capacity_exhausted_error("local", "failed to create volume file", &enospc)
                .expect("ENOSPC on any class must map to a capacity refusal");
            assert!(matches!(local, ChvError::ResourceExhausted { .. }));
            let message = local.to_string();
            assert!(message.contains("CAPACITY_EXHAUSTED:"));
            assert!(
                !message.contains("NFS_CAPACITY_EXHAUSTED"),
                "a non-nfs class must not claim the nfs code: {message}"
            );
        }

        let denied = std::io::Error::from_raw_os_error(libc::EACCES);
        assert!(
            capacity_exhausted_error("nfs", "failed to create volume file", &denied).is_none(),
            "non-capacity errors keep their existing mapping"
        );
    }

    /// #939: the copy/publish pipeline maps `ENOSPC`/`EDQUOT` to the
    /// resource-exhausted class (the copy cannot succeed on retry), while an
    /// unrelated I/O failure stays `BackendUnavailable`.
    #[test]
    fn copy_errors_classify_capacity_separately_from_backend_outage() {
        for exhausted in [
            std::io::Error::from_raw_os_error(libc::ENOSPC),
            std::io::Error::from_raw_os_error(libc::EDQUOT),
        ] {
            let error = LocalFileBackend::copy_error(
                CopyContext::local(CopyOp::Snapshot, "vol-1"),
                "failed to copy file",
                &exhausted,
            );
            assert!(
                matches!(error, ChvError::ResourceExhausted { .. }),
                "capacity failure must be resource exhausted, got {error:?}"
            );
            assert_eq!(
                error.error_code(),
                chv_errors::ErrorCode::RESOURCE_EXHAUSTED
            );
            assert_ne!(
                error.error_code(),
                chv_errors::ErrorCode::BACKEND_UNAVAILABLE
            );
            assert!(error.to_string().contains("CAPACITY_EXHAUSTED:"));
        }

        let denied = std::io::Error::from_raw_os_error(libc::EACCES);
        let error = LocalFileBackend::copy_error(
            CopyContext::local(CopyOp::Snapshot, "vol-1"),
            "failed to copy file",
            &denied,
        );
        assert!(
            matches!(error, ChvError::BackendUnavailable { .. }),
            "a non-capacity I/O error keeps the backend-unavailable class, got {error:?}"
        );
    }

    /// #946: a clone copy that runs out of capacity names the same
    /// `CLONE_CAPACITY` refusal the pre-copy check produces, for every
    /// capacity error shape. A non-capacity error keeps the backend mapping.
    #[test]
    fn copy_error_for_a_clone_names_the_clone_capacity_refusal() {
        for exhausted in [
            std::io::Error::from_raw_os_error(libc::ENOSPC),
            std::io::Error::from_raw_os_error(libc::EDQUOT),
            std::io::Error::from(std::io::ErrorKind::StorageFull),
            std::io::Error::from(std::io::ErrorKind::QuotaExceeded),
        ] {
            let error = LocalFileBackend::copy_error(
                CopyContext::local(CopyOp::Clone, "vol-1"),
                "failed to write copy",
                &exhausted,
            );
            assert!(
                matches!(error, ChvError::CloneCapacity { .. }),
                "a clone capacity failure must be the clone refusal, got {error:?}"
            );
            assert_eq!(error.error_code(), chv_errors::ErrorCode::CLONE_CAPACITY);
            assert!(
                error.to_string().contains("for clone"),
                "the reason must name the clone copy step: {error}"
            );
        }

        let denied = std::io::Error::from_raw_os_error(libc::EACCES);
        let error = LocalFileBackend::copy_error(
            CopyContext::local(CopyOp::Clone, "vol-1"),
            "failed to write copy",
            &denied,
        );
        assert!(
            matches!(error, ChvError::BackendUnavailable { .. }),
            "a non-capacity I/O error keeps the backend-unavailable class, got {error:?}"
        );
    }

    /// #946/#983: an `nfs` copy that runs out of capacity names the
    /// storage-profile contract's `NFS_CAPACITY_EXHAUSTED` prefix regardless
    /// of the operation kind, never claims the clone refusal, and records the
    /// contract's degraded health observation with the same reason bytes.
    /// Restore is included because it is the only `nfs` copy path not fenced
    /// by #968.
    #[tokio::test]
    async fn copy_error_for_an_nfs_class_names_nfs_capacity_exhausted() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        for op in [CopyOp::Snapshot, CopyOp::Clone, CopyOp::Restore] {
            let exhausted = std::io::Error::from_raw_os_error(libc::ENOSPC);
            let error = LocalFileBackend::copy_error(
                CopyContext::new(op, "vol-1", "nfs"),
                "failed to write copy",
                &exhausted,
            );
            assert!(
                matches!(error, ChvError::ResourceExhausted { .. }),
                "an nfs capacity failure stays resource exhausted, got {error:?}"
            );
            let message = error.to_string();
            assert!(
                message.contains("NFS_CAPACITY_EXHAUSTED:"),
                "nfs must carry the contract prefix: {message}"
            );
            assert!(
                !message.contains("CLONE_CAPACITY"),
                "an nfs copy must not claim the clone code: {message}"
            );

            backend
                .record_capacity_refusal("vol-1", "nfs", &error)
                .await;
            let observation = backend
                .degraded_observation("vol-1")
                .await
                .expect("an nfs capacity refusal must record a degraded observation");
            assert_eq!(observation.code, "NFS_CAPACITY_EXHAUSTED");
            let ChvError::ResourceExhausted { reason } = &error else {
                unreachable!("asserted above");
            };
            assert_eq!(
                &observation.last_error, reason,
                "the observation must reuse the refusal's own reason bytes"
            );
        }

        let denied = std::io::Error::from_raw_os_error(libc::EACCES);
        let error = LocalFileBackend::copy_error(
            CopyContext::new(CopyOp::Snapshot, "vol-1", "nfs"),
            "failed to write copy",
            &denied,
        );
        assert!(
            matches!(error, ChvError::BackendUnavailable { .. }),
            "a non-capacity I/O error keeps the backend-unavailable class, got {error:?}"
        );
    }

    /// #946: a volume is unknown only when it was never opened through this
    /// process and no hydrated session supplied its class — the #967
    /// sessionless detached carrier. For that shape the historic `local`
    /// assumption still applies; it is not a fallback for lost state.
    #[tokio::test]
    async fn volume_class_defaults_to_local_for_a_never_opened_volume() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        assert_eq!(backend.volume_class("vol-never-opened").await, "local");
    }

    /// #946: `note_volume_class` is the restart/idempotent-open repopulation
    /// hook; it records a non-default class without reopening the volume.
    #[tokio::test]
    async fn note_volume_class_repopulates_the_registry() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        backend.note_volume_class("vol-1", "nfs").await;
        assert_eq!(backend.volume_class("vol-1").await, "nfs");
    }

    /// #946: the registry lifecycle. `open` records the locator's class,
    /// `close` retains it (a detached volume may snapshot/clone after the
    /// session closes), and `destroy` removes the entry.
    #[tokio::test]
    async fn local_backend_class_registry_survives_close_and_clears_on_destroy() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        std::fs::write(dir.path().join("vol.img"), b"payload").unwrap();
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "vol.img".to_string(),
            options: Default::default(),
        };

        let export = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .unwrap();
        assert_eq!(backend.volume_class("vol-1").await, "local");

        // Simulate a rehydrated non-default class, then close: it survives.
        backend.note_volume_class("vol-1", "nfs").await;
        backend
            .close("vol-1", &export.attachment_handle)
            .await
            .unwrap();
        assert_eq!(
            backend.volume_class("vol-1").await,
            "nfs",
            "close must not drop the class: a detached volume may copy after it"
        );

        backend.destroy("vol-1", &locator).await.unwrap();
        assert!(
            backend.volume_classes.read().await.get("vol-1").is_none(),
            "destroy must remove the class entry"
        );
        assert_eq!(
            backend.volume_class("vol-1").await,
            "local",
            "a destroyed volume falls back to the historic default"
        );
    }

    #[tokio::test]
    async fn local_backend_open_resolves_path() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "test.img".to_string(),
            options: Default::default(),
        };

        let export = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .unwrap();
        assert_eq!(export.export_kind, "raw");
        assert!(export.export_path.ends_with("test.img"));
    }

    /// #513 PR 1 (the stord half of the DP2 open-with-size contract):
    /// a sized open of an absent path provisions the sparse raw volume
    /// AT the requested capacity — the behavior the standalone
    /// volume-create carrier depends on (the agent's create handler
    /// opens with `size_bytes`; a sizeless open would fall back to the
    /// default sparse size and mint a mis-sized volume). The relative
    /// locator is the standalone shape (resolved under the backend's
    /// runtime dir — no VM dir).
    #[tokio::test]
    async fn local_backend_create_on_open_materializes_the_requested_size() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "standalone.img".to_string(),
            options: std::iter::once(("size_bytes".to_string(), "4096".to_string())).collect(),
        };

        let export = backend
            .open("vol-cr-1", &locator, &DevicePolicy::default())
            .await
            .unwrap();
        let path = std::path::PathBuf::from(&export.export_path);
        assert_eq!(
            path,
            dir.path().join("standalone.img"),
            "a relative locator resolves under the runtime dir"
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            4096,
            "the provisioned sparse file must carry the requested capacity, not the default"
        );

        // Idempotent re-open at the same size (the retry shape): the
        // existing file opens as-is, unchanged.
        let again = backend
            .open("vol-cr-1", &locator, &DevicePolicy::default())
            .await
            .unwrap();
        assert_eq!(again.attachment_handle, export.attachment_handle);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);
    }

    #[tokio::test]
    async fn local_backend_idempotent_open() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "vol.img".to_string(),
            options: Default::default(),
        };

        let e1 = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .unwrap();
        let e2 = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .unwrap();
        assert_eq!(e1.attachment_handle, e2.attachment_handle);
    }

    #[tokio::test]
    async fn local_backend_qcow2_detection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.qcow2");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(b"QFI\xfb").unwrap();
            f.write_all(&[0u8; 100]).unwrap();
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: path.to_string_lossy().to_string(),
            options: Default::default(),
        };

        let export = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .unwrap();
        assert_eq!(export.export_kind, "qcow2");
    }

    #[tokio::test]
    async fn local_backend_rejects_wrong_class() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let locator = BackendLocator {
            backend_class: "iscsi".to_string(),
            locator: "tgt".to_string(),
            options: Default::default(),
        };

        let res = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await;
        assert!(matches!(res, Err(ChvError::BackendUnavailable { .. })));
    }

    #[tokio::test]
    async fn local_backend_attach_succeeds_with_valid_handle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.img");
        std::fs::File::create(&path).unwrap();

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let handle = "local-vol-1-vol.img";
        let export = backend.attach("vol-1", handle, "vm-1").await.unwrap();

        assert_eq!(export.export_kind, "raw");
        assert_eq!(export.attachment_handle, handle);
        assert!(export.export_path.ends_with("vol.img"));
    }

    #[tokio::test]
    async fn local_backend_attach_fails_with_invalid_handle() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());

        let res = backend.attach("vol-1", "iscsi-vol-1-target", "vm-1").await;
        assert!(matches!(res, Err(ChvError::BackendUnavailable { .. })));
    }

    #[tokio::test]
    async fn local_backend_detach_succeeds_with_valid_handle() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };

        let res = backend
            .detach("vol-1", "local-vol-1-vol.img", ownership, false)
            .await;
        assert!(res.is_ok());
    }

    #[tokio::test]
    async fn local_backend_detach_force_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };

        let res = backend
            .detach("vol-1", "local-vol-1-vol.img", ownership, true)
            .await;
        assert!(res.is_ok());
    }

    #[tokio::test]
    async fn local_backend_resize_raw_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.img");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(&[0u8; 512]).unwrap();
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let handle = "local-vol-1-vol.img";
        backend.resize("vol-1", handle, 1024).await.unwrap();

        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.len(), 1024);
    }

    #[tokio::test]
    async fn local_backend_set_device_policy_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };

        let res = backend
            .detach("vol-1", "local-vol-1-vol.img", ownership, false)
            .await;
        assert!(res.is_ok());
    }

    #[tokio::test]
    async fn local_backend_resize_rejects_invalid_handle() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());

        let res = backend.resize("vol-1", "iscsi-vol-1-target", 1024).await;
        assert!(matches!(res, Err(ChvError::BackendUnavailable { .. })));
    }

    #[tokio::test]
    async fn local_backend_resize_missing_file_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());

        let res = backend.resize("vol-1", "local-vol-1-vol.img", 1024).await;
        assert!(matches!(res, Err(ChvError::NotFound { .. })));
    }

    #[tokio::test]
    async fn local_backend_resize_malformed_qcow2_returns_backend_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.qcow2");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(b"QFI\xfb").unwrap();
            f.write_all(&[0u8; 100]).unwrap();
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let res = backend.resize("vol-1", "local-vol-1-vol.qcow2", 1024).await;
        assert!(matches!(res, Err(ChvError::BackendUnavailable { .. })));
    }

    #[tokio::test]
    async fn local_backend_prepare_snapshot_raw_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.img");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(&[0u8; 512]).unwrap();
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let handle = "local-vol-1-vol.img";
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        backend
            .prepare_snapshot("vol-1", handle, ownership, "snap1")
            .await
            .unwrap();

        let dest = dir.path().join("vol-1-snap1.img");
        assert!(dest.exists());
        assert_eq!(std::fs::metadata(&dest).unwrap().len(), 512);
        // M5: the atomic publish leaves no `.part` sibling behind.
        let parts: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(parts.is_empty(), "no .part residue after a successful copy");
    }

    /// M3: a qcow2 source is a capability refusal with the E04 contract code,
    /// never `InvalidArgument{field:"format"}`.
    #[tokio::test]
    async fn local_backend_prepare_snapshot_qcow2_is_typed_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.img");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(b"QFI\xfb").unwrap();
            f.write_all(&[0u8; 512]).unwrap();
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        let error = backend
            .prepare_snapshot("vol-1", "local-vol-1-vol.img", ownership, "snap1")
            .await
            .expect_err("qcow2 snapshot must fail closed");
        assert!(matches!(error, ChvError::SnapshotUnsupportedBackend { .. }));
        assert_eq!(
            error.error_code(),
            chv_errors::ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND
        );
    }

    #[tokio::test]
    async fn local_backend_prepare_clone_qcow2_is_typed_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.img");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(b"QFI\xfb").unwrap();
            f.write_all(&[0u8; 512]).unwrap();
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        let error = backend
            .prepare_clone("vol-1", "local-vol-1-vol.img", ownership, "clone1")
            .await
            .expect_err("qcow2 clone must fail closed");
        assert!(matches!(error, ChvError::SnapshotUnsupportedBackend { .. }));
    }

    /// #968: a shared-storage source must not be copied into the local
    /// runtime dir. The class fact is the filesystem identity: an NFS export
    /// source is refused typed before any artifact exists anywhere, even when
    /// its path is spelled inside the runtime dir (an export mounted beneath
    /// it) and even though Core-managed local VM disks legitimately use
    /// absolute paths outside the runtime dir.
    #[tokio::test]
    async fn local_backend_snapshot_of_nfs_source_refuses_before_copy() {
        let runtime = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        let source = shared.path().join("vol.img");
        std::fs::write(&source, vec![0u8; 4096]).unwrap();

        let backend = LocalFileBackend::new(runtime.path().to_path_buf());
        let error = backend
            .copy_volume(
                CopyContext::local(CopyOp::Snapshot, "vol-1"),
                &format!("local-vol-1-{}", source.display()),
                "vol-1-snap1.img",
                "qcow2 snapshot not supported",
                false,
                |_| Ok((i64::from(NFS_SUPER_MAGIC), 0)),
            )
            .await
            .expect_err("an NFS-source snapshot must fail closed");
        assert!(matches!(error, ChvError::SnapshotUnsupportedBackend { .. }));
        assert_eq!(
            error.error_code(),
            chv_errors::ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND
        );
        assert!(
            error.to_string().contains("E11"),
            "the refusal must name the missing work: {error}"
        );
        assert_eq!(
            std::fs::read_dir(runtime.path()).unwrap().count(),
            0,
            "no artifact (including a .part) may be written under the runtime dir"
        );
        assert!(
            !shared.path().join("vol-1-snap1.img").exists(),
            "this fix does not publish beside the source"
        );
    }

    /// #968: clone has the same destination rule as snapshot.
    #[tokio::test]
    async fn local_backend_clone_of_nfs_source_refuses_before_copy() {
        let runtime = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        std::fs::write(shared.path().join("vol.img"), vec![0u8; 4096]).unwrap();

        let backend = LocalFileBackend::new(runtime.path().to_path_buf());
        let error = backend
            .copy_volume(
                CopyContext::local(CopyOp::Clone, "vol-1"),
                &format!("local-vol-1-{}", shared.path().join("vol.img").display()),
                "clone1.img",
                "qcow2 clone not supported",
                true,
                |_| Ok((i64::from(NFS_SUPER_MAGIC), 0)),
            )
            .await
            .expect_err("an NFS-source clone must fail closed");
        assert!(matches!(error, ChvError::SnapshotUnsupportedBackend { .. }));
        assert_eq!(
            std::fs::read_dir(runtime.path()).unwrap().count(),
            0,
            "no artifact (including a .part) may be written under the runtime dir"
        );
        assert!(!shared.path().join("clone1.img").exists());
    }

    /// #968 review: an NFS export mounted *beneath* the runtime dir is still
    /// shared storage. A lexical `starts_with(runtime_dir)` test would let it
    /// through and fill the local filesystem, so the decision uses statfs.
    #[tokio::test]
    async fn local_backend_snapshot_refuses_an_nfs_export_mounted_under_runtime_dir() {
        let runtime = tempfile::tempdir().unwrap();
        let mount = runtime.path().join("chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let source = mount.join("vol.img");
        std::fs::write(&source, vec![0u8; 4096]).unwrap();

        let backend = LocalFileBackend::new(runtime.path().to_path_buf());
        let error = backend
            .copy_volume(
                CopyContext::local(CopyOp::Snapshot, "vol-1"),
                &format!("local-vol-1-{}", source.display()),
                "vol-1-snap1.img",
                "qcow2 snapshot not supported",
                false,
                |_| Ok((i64::from(NFS_SUPER_MAGIC), 0)),
            )
            .await
            .expect_err("an NFS export under the runtime dir must fail closed");
        assert!(matches!(error, ChvError::SnapshotUnsupportedBackend { .. }));
        assert!(
            !runtime.path().join("vol-1-snap1.img").exists(),
            "no artifact may be written"
        );
        assert!(source.exists(), "the source must be untouched");
    }

    /// #968 review round 2: if the filesystem class cannot be established,
    /// the copy fails closed rather than assuming local storage.
    #[tokio::test]
    async fn local_backend_snapshot_fails_closed_when_statfs_fails() {
        let runtime = tempfile::tempdir().unwrap();
        let source_dir = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("vol.img");
        std::fs::write(&source, vec![0u8; 4096]).unwrap();

        let backend = LocalFileBackend::new(runtime.path().to_path_buf());
        let error = backend
            .copy_volume(
                CopyContext::local(CopyOp::Snapshot, "vol-1"),
                &format!("local-vol-1-{}", source.display()),
                "vol-1-snap1.img",
                "qcow2 snapshot not supported",
                false,
                |_| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            )
            .await
            .expect_err("an unclassifiable source must not be copied");
        assert!(matches!(error, ChvError::BackendUnavailable { .. }));
        assert_eq!(
            std::fs::read_dir(runtime.path()).unwrap().count(),
            0,
            "no artifact (including a .part) may be written when statfs fails"
        );
    }

    /// #968 review: Core-managed local VM disks live at an absolute
    /// `{vm_dir}/{volume_id}.img` outside stord's runtime dir on a LOCAL
    /// filesystem. Those are the E04 primary flow and must keep working; the
    /// refusal keys on the filesystem, never on the path shape.
    #[tokio::test]
    async fn local_backend_snapshots_a_local_disk_at_an_absolute_path_outside_runtime_dir() {
        let runtime = tempfile::tempdir().unwrap();
        let vm_dir = tempfile::tempdir().unwrap();
        let source = vm_dir.path().join("vol-1.img");
        std::fs::write(&source, vec![7u8; 8192]).unwrap();

        let backend = LocalFileBackend::new(runtime.path().to_path_buf());
        backend
            .prepare_snapshot(
                "vol-1",
                &format!("local-vol-1-{}", source.display()),
                chv_common::AttachmentOwnership {
                    vm_id: String::new(),
                    operation_id: Some("op-snapshot".to_string()),
                    requester: None,
                },
                "snap1",
            )
            .await
            .expect("a local VM disk snapshot must not be classified as shared storage");
        let dest = runtime.path().join("vol-1-snap1.img");
        assert_eq!(std::fs::metadata(&dest).unwrap().len(), 8192);
        assert_eq!(
            std::fs::read_dir(runtime.path()).unwrap().count(),
            1,
            "only the published artifact may exist (no .part residue)"
        );
    }

    /// #967 review: `chv-stord` selects the backend at runtime and erases it
    /// to `Box<dyn StorageBackend>`; the capability must survive that.
    #[test]
    fn boxed_local_backend_forwards_the_detached_carrier_capability() {
        let dir = tempfile::tempdir().unwrap();
        let backend: Box<dyn StorageBackend> =
            Box::new(LocalFileBackend::new(dir.path().to_path_buf()));
        assert!(
            backend.serves_detached_local_carrier(),
            "the boxed production shape must keep the local carrier capability"
        );
    }

    /// M3: the clone capacity producer refuses when the source is larger than
    /// the destination filesystem's free space, and allows a copy that exactly
    /// fits. The decision is unit-tested directly so the test cannot be
    /// skewed by other tests changing free space concurrently.
    #[test]
    fn local_backend_clone_capacity_refuses_oversized_and_allows_exact_fit() {
        let error = LocalFileBackend::clone_capacity_refusal("vol-1", 100, 101, "clone")
            .expect("an oversized clone must be refused");
        assert!(matches!(error, ChvError::CloneCapacity { .. }));
        assert_eq!(error.error_code(), chv_errors::ErrorCode::CLONE_CAPACITY);
        assert!(
            LocalFileBackend::clone_capacity_refusal("vol-1", 101, 101, "clone").is_none(),
            "a copy that exactly fits must be allowed"
        );
    }

    /// M5: when the final publish fails (here the final name is occupied by a
    /// directory), the temp copy is removed and no truncated final artifact is
    /// exposed.
    #[tokio::test]
    async fn local_backend_failed_publish_leaves_no_final_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.img");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(&[0u8; 512]).unwrap();
        }
        // Occupy the final name with a non-empty directory so the atomic
        // rename cannot succeed.
        let dest = dir.path().join("vol-1-snap1.img");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("keep"), b"x").unwrap();

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        let error = backend
            .prepare_snapshot("vol-1", "local-vol-1-vol.img", ownership, "snap1")
            .await
            .expect_err("a failed publish must fail closed");
        assert!(matches!(error, ChvError::BackendUnavailable { .. }));
        assert!(dest.is_dir(), "the pre-existing final name is untouched");
        let parts: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(
            parts.is_empty(),
            "the failed copy must clean up its .part file"
        );
    }

    /// M5/#939: a write failure *during* the copy (the `.part` target is a
    /// symlink to `/dev/full`, so the first write returns ENOSPC) is a
    /// resource-exhaustion refusal, leaves no final-named artifact and removes
    /// the temp entry.
    #[tokio::test]
    async fn local_backend_mid_copy_failure_leaves_no_final_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.img");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(&[7u8; 4096]).unwrap();
        }
        let part = dir
            .path()
            .join(format!(".vol-1-snap1.img.{}.part", std::process::id()));
        std::os::unix::fs::symlink("/dev/full", &part).unwrap();

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        let error = backend
            .prepare_snapshot("vol-1", "local-vol-1-vol.img", ownership, "snap1")
            .await
            .expect_err("a write failure must fail the snapshot");
        assert!(
            matches!(error, ChvError::ResourceExhausted { .. }),
            "ENOSPC during the copy must be resource exhausted, got {error:?}"
        );
        assert_eq!(
            error.error_code(),
            chv_errors::ErrorCode::RESOURCE_EXHAUSTED
        );
        assert!(
            !dir.path().join("vol-1-snap1.img").exists(),
            "no final artifact may appear after a failed copy"
        );
        assert!(
            !part.exists(),
            "the failed copy must remove its .part entry"
        );
    }

    /// #946: the clone analogue of
    /// `local_backend_mid_copy_failure_leaves_no_final_artifact`. The pre-copy
    /// capacity probe passes, then the write to the `/dev/full`-backed `.part`
    /// returns ENOSPC. A clone must surface the `CLONE_CAPACITY` contract
    /// refusal (not the generic `RESOURCE_EXHAUSTED`), and still leave no
    /// artifact behind.
    #[tokio::test]
    async fn local_backend_mid_copy_clone_failure_names_the_clone_capacity_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.img");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(&[7u8; 4096]).unwrap();
        }
        let part = dir
            .path()
            .join(format!(".clone1.img.{}.part", std::process::id()));
        std::os::unix::fs::symlink("/dev/full", &part).unwrap();

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        let error = backend
            .prepare_clone("vol-1", "local-vol-1-vol.img", ownership, "clone1")
            .await
            .expect_err("a write failure must fail the clone");
        assert!(
            matches!(error, ChvError::CloneCapacity { .. }),
            "ENOSPC during a clone copy must be the clone refusal, got {error:?}"
        );
        assert_eq!(error.error_code(), chv_errors::ErrorCode::CLONE_CAPACITY);
        assert!(
            !dir.path().join("clone1.img").exists(),
            "no final clone artifact may appear after a failed copy"
        );
        assert!(
            !part.exists(),
            "the failed copy must remove its .part entry"
        );
    }

    /// #946: a snapshot copy of a volume recorded as the `nfs` class names the
    /// storage-profile contract prefix. The source is on a local filesystem so
    /// the #968 source-fence does not fire; only the recorded class decides
    /// the refusal text.
    #[tokio::test]
    async fn local_backend_mid_copy_nfs_class_failure_names_nfs_capacity_exhausted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.img");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(&[7u8; 4096]).unwrap();
        }
        let part = dir
            .path()
            .join(format!(".vol-1-snap1.img.{}.part", std::process::id()));
        std::os::unix::fs::symlink("/dev/full", &part).unwrap();

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        backend
            .volume_classes
            .write()
            .await
            .insert("vol-1".to_string(), "nfs".to_string());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        let error = backend
            .prepare_snapshot("vol-1", "local-vol-1-vol.img", ownership, "snap1")
            .await
            .expect_err("a write failure must fail the snapshot");
        assert!(
            matches!(error, ChvError::ResourceExhausted { .. }),
            "an nfs capacity failure stays resource exhausted, got {error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("NFS_CAPACITY_EXHAUSTED:"),
            "an nfs-class copy must carry the contract prefix: {message}"
        );
        let ChvError::ResourceExhausted { reason } = &error else {
            unreachable!("asserted above");
        };
        // #983: the refusal also records the contract's degraded health
        // observation, with the refusal's own reason bytes.
        let observation = backend
            .degraded_observation("vol-1")
            .await
            .expect("an nfs-class mid-copy ENOSPC must record a degraded observation");
        assert_eq!(observation.code, "NFS_CAPACITY_EXHAUSTED");
        assert_eq!(&observation.last_error, reason);
        let health = backend
            .degraded_health("vol-1")
            .await
            .expect("the fresh observation must surface through degraded_health");
        assert_eq!(health.status, "degraded");
        assert_eq!(health.backend_state, "degraded");
        assert_eq!(&health.last_error, reason);
        assert!(
            !dir.path().join("vol-1-snap1.img").exists(),
            "no final artifact may appear after a failed copy"
        );
        assert!(
            !part.exists(),
            "the failed copy must remove its .part entry"
        );
    }

    /// #983: the create/open materialisation path records the contract's
    /// degraded observation for an `nfs` capacity refusal, reusing the
    /// refusal's own reason bytes, and exposes it through `degraded_health`.
    /// `open` performs the recording after its blocking materialisation step
    /// returns; this exercises that exact seam with the same refusal builder
    /// `open` uses (synthesising an ENOSPC from `std::fs::File::create`
    /// needs a full filesystem or a privileged mount).
    #[tokio::test]
    async fn nfs_class_capacity_refusal_records_a_degraded_observation() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let enospc = std::io::Error::from_raw_os_error(libc::ENOSPC);
        let error = capacity_exhausted_error("nfs", "failed to create volume file", &enospc)
            .expect("ENOSPC on nfs must be a capacity refusal");
        let ChvError::ResourceExhausted { reason } = &error else {
            unreachable!("capacity_exhausted_error builds ResourceExhausted");
        };

        backend
            .record_capacity_refusal("vol-1", "nfs", &error)
            .await;

        let observation = backend
            .degraded_observation("vol-1")
            .await
            .expect("an nfs capacity refusal must record an observation");
        assert_eq!(observation.code, "NFS_CAPACITY_EXHAUSTED");
        assert_eq!(&observation.last_error, reason);
        assert!(observation
            .last_error
            .contains("failed to create volume file"));

        let health = backend.degraded_health("vol-1").await.unwrap();
        assert_eq!(health.status, "degraded");
        assert_eq!(health.backend_state, "degraded");
        assert_eq!(&health.last_error, reason);
        assert!(
            !health.status.contains("unavailable"),
            "one refusal is degraded, never unavailable: {health:?}"
        );
    }

    /// #983: a fresh observation is visible only inside the TTL; at the TTL
    /// boundary it reads as absent. The clock is a parameter so the test never
    /// sleeps.
    #[tokio::test]
    async fn degraded_observation_expires_at_the_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let recorded_at = 1_000_000u64;
        backend
            .record_degraded_at("vol-1", "NFS_CAPACITY_EXHAUSTED: full", recorded_at)
            .await;

        assert!(
            backend
                .degraded_observation_at("vol-1", recorded_at + DEGRADED_OBSERVATION_TTL_MS - 1)
                .await
                .is_some(),
            "an observation inside the TTL must still be visible"
        );
        assert!(
            backend
                .degraded_observation_at("vol-1", recorded_at + DEGRADED_OBSERVATION_TTL_MS)
                .await
                .is_none(),
            "an observation at the TTL boundary must read as absent"
        );

        // An observation recorded at the epoch is long expired against the
        // real clock, so the health surface must not resurrect it.
        backend
            .record_degraded_at("vol-2", "NFS_CAPACITY_EXHAUSTED: full", 0)
            .await;
        assert!(
            backend.degraded_health("vol-2").await.is_none(),
            "an expired observation must not surface through degraded_health"
        );
    }

    /// #983: only the `nfs` class emits the export-health observation. A
    /// non-`nfs` capacity refusal keeps its generic `CAPACITY_EXHAUSTED`
    /// reason and records nothing, and an `nfs`-class non-capacity error does
    /// not record either.
    #[tokio::test]
    async fn non_nfs_capacity_refusal_records_no_degraded_observation() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let enospc = std::io::Error::from_raw_os_error(libc::ENOSPC);

        let local_error =
            capacity_exhausted_error("local", "failed to create volume file", &enospc)
                .expect("ENOSPC maps for every class");
        backend
            .record_capacity_refusal("vol-1", "local", &local_error)
            .await;
        assert!(
            backend.degraded_observation("vol-1").await.is_none(),
            "a non-nfs class must not record an export observation"
        );

        let non_capacity = ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: "EACCES".to_string(),
        };
        backend
            .record_capacity_refusal("vol-2", "nfs", &non_capacity)
            .await;
        assert!(
            backend.degraded_observation("vol-2").await.is_none(),
            "a non-capacity error must not record an observation"
        );
    }

    /// #983: a successful open of the same volume converges the observation
    /// (the create path is retried after space is freed).
    #[tokio::test]
    async fn successful_open_clears_the_degraded_observation() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        backend
            .record_degraded("vol-1", "NFS_CAPACITY_EXHAUSTED: full")
            .await;
        let mut options = std::collections::HashMap::new();
        options.insert("size_bytes".to_string(), "4096".to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "vol-1.img".to_string(),
            options,
        };

        backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .expect("the retried open must succeed");

        assert!(
            backend.degraded_observation("vol-1").await.is_none(),
            "a successful open must clear the observation"
        );
    }

    /// #983: a successful live-session `health()` probe converges the
    /// observation.
    #[tokio::test]
    async fn successful_health_probe_clears_the_degraded_observation() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        std::fs::File::create(dir.path().join("vol.img")).unwrap();
        backend
            .record_degraded("vol-1", "NFS_CAPACITY_EXHAUSTED: full")
            .await;

        let health = backend
            .health("vol-1", "local-vol-1-vol.img")
            .await
            .unwrap();

        assert_eq!(health.status, "healthy");
        assert!(
            backend.degraded_observation("vol-1").await.is_none(),
            "a successful probe must clear the observation"
        );
    }

    /// #983: a clone whose copy runs out of capacity on an `nfs`-class
    /// volume records the same degraded observation.
    #[tokio::test]
    async fn local_backend_mid_copy_clone_nfs_class_failure_records_a_degraded_observation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.img");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(&[7u8; 4096]).unwrap();
        }
        let part = dir
            .path()
            .join(format!(".clone1.img.{}.part", std::process::id()));
        std::os::unix::fs::symlink("/dev/full", &part).unwrap();

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        backend.record_volume_class("vol-1", "nfs").await;
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        let error = backend
            .prepare_clone("vol-1", "local-vol-1-vol.img", ownership, "clone1")
            .await
            .expect_err("a write failure must fail the clone");
        let ChvError::ResourceExhausted { reason } = &error else {
            panic!("an nfs-class clone capacity failure must stay resource exhausted: {error:?}");
        };
        assert!(reason.starts_with("NFS_CAPACITY_EXHAUSTED: "));

        let observation = backend
            .degraded_observation("vol-1")
            .await
            .expect("an nfs-class clone ENOSPC must record a degraded observation");
        assert_eq!(observation.code, "NFS_CAPACITY_EXHAUSTED");
        assert_eq!(&observation.last_error, reason);
    }

    /// #983: destroying a volume drops its observation, so a later volume
    /// reusing the id never inherits a stale refusal.
    #[tokio::test]
    async fn destroy_impl_clears_the_degraded_observation() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        backend
            .record_degraded("vol-1", "NFS_CAPACITY_EXHAUSTED: full")
            .await;
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "vol-1.img".to_string(),
            options: std::collections::HashMap::new(),
        };

        backend
            .destroy_impl("vol-1", &locator, statfs_export)
            .await
            .expect("an absent carrier is an idempotent destroy");

        assert!(
            backend.degraded_observation("vol-1").await.is_none(),
            "destroy must clear the observation"
        );
        assert!(
            backend.degraded_health("vol-1").await.is_none(),
            "a destroyed volume must not report degraded health"
        );
    }

    /// #956: an unarmed guard removes the temporary on drop, covering the
    /// cancellation/early-return/panic paths that never reach an error branch.
    #[test]
    fn copy_temp_guard_removes_unpublished_temp_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join(".vol-1-snap1.img.4242.part");
        std::fs::write(&temp, b"partial").unwrap();

        drop(CopyTempGuard::new(temp.clone()));

        assert!(!temp.exists(), "an armed guard must remove its temp");
    }

    /// #956: after the rename publishes the artifact, disarming the guard
    /// leaves the path alone.
    #[test]
    fn copy_temp_guard_does_not_remove_after_disarm() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join(".vol-1-snap1.img.4242.part");
        std::fs::write(&temp, b"partial").unwrap();

        let mut guard = CopyTempGuard::new(temp.clone());
        guard.disarm();
        drop(guard);

        assert!(
            temp.exists(),
            "a disarmed guard must not remove a published artifact"
        );
    }

    /// #956 review: the old `std::fs::copy` copied the source's permission
    /// bits; the future-owned loop must too instead of publishing the
    /// umask-filtered default from `OpenOptions`. No process-global umask
    /// change: for any umask, at least one of these source modes differs from
    /// `0666 & !umask`, so a missing fchmod fails the test.
    #[tokio::test]
    async fn copy_to_part_preserves_source_permission_bits() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());

        for mode in [0o640, 0o600, 0o444] {
            let source = dir.path().join(format!("source-{mode:o}.img"));
            std::fs::write(&source, b"payload").unwrap();
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(mode)).unwrap();

            let dest = backend
                .copy_to_part(
                    &source,
                    &format!("copied-{mode:o}.img"),
                    CopyContext::local(CopyOp::Snapshot, "vol-1"),
                )
                .await
                .unwrap();

            let published = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o7777;
            assert_eq!(
                published, mode,
                "the published artifact must keep the source mode {mode:o}, got {published:o}"
            );
            // The token must be bound before the source mode is applied: a
            // non-root service cannot fsetxattr after fchmod(0444).
            let published_file = open_local_snapshot(&dest).unwrap();
            assert!(
                read_snapshot_identity_fd(published_file.as_raw_fd())
                    .unwrap()
                    .is_some(),
                "snapshot copy for source mode {mode:o} must carry an identity token"
            );
        }
    }

    /// #956: cancellation is a drop of the still-pending copy future, not an
    /// `Err`. Drive the REAL copy helper over a sparse 64 MiB source, wait
    /// (by yielding, never sleeping) until it has created the guard-owned temp
    /// and written a chunk, assert it is still `Pending`, then drop it. The
    /// `.part` must disappear, no final artifact may appear, and the source
    /// must be untouched.
    ///
    /// Why this provably cannot complete before the drop: `copy_to_part` is
    /// future-owned and each 1 MiB read/write is awaited; under `cfg(test)` the
    /// loop also yields after every chunk, so at most one chunk can advance per
    /// poll. The test registers a hook for its own temp path and breaks out once
    /// that per-copy counter moves, far short of 64 MiB, then asserts the poll
    /// that wrote it returned `Pending`.
    ///
    /// The chunk boundary is the representative await point for cancellation:
    /// `flush`, `sync_all`, and the pre-rename work all live in the same guard
    /// scope and follow the same drop-cleanup path. `rename` is the documented
    /// commit point (see `copy_to_part`), so a drop after it may publish a
    /// complete artifact by design, not a partial one.
    #[tokio::test]
    async fn copy_to_part_cancellation_removes_temp_and_keeps_source() {
        use std::future::Future;
        use std::task::{Context, Waker};

        const SOURCE_BYTES: u64 = 64 * 1024 * 1024;

        // `tokio::fs` opens/reads/writes run on the blocking pool. Await a
        // no-op blocking task between polls so the test thread parks and lets
        // those tasks run; this is a scheduler turn, not a timing sleep.
        async fn blocking_pool_turn() {
            tokio::task::spawn_blocking(|| {})
                .await
                .expect("blocking pool join");
        }

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("vol.img");
        {
            let file = std::fs::File::create(&source).unwrap();
            file.set_len(SOURCE_BYTES).unwrap();
        }
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let part = dir
            .path()
            .join(format!(".vol-1-snap1.img.{}.part", std::process::id()));
        let final_artifact = dir.path().join("vol-1-snap1.img");
        let chunks = register_copy_hook(&part);

        let mut future = Box::pin(backend.copy_to_part(
            &source,
            "vol-1-snap1.img",
            CopyContext::local(CopyOp::Snapshot, "vol-1"),
        ));
        let mut context = Context::from_waker(Waker::noop());

        // The first polls schedule the blocking-pool source open; yield to let
        // it run without any timing-based wait.
        let mut temp_created = false;
        for _ in 0..1_000 {
            assert!(
                future.as_mut().poll(&mut context).is_pending(),
                "the copy must not finish before cancellation"
            );
            if part.exists() {
                temp_created = true;
                break;
            }
            blocking_pool_turn().await;
        }
        assert!(temp_created, "the copy must create its .part temp");

        // Advance until the real loop has processed a chunk and suspended at
        // the test-only yield, then cancel. 64 MiB cannot finish in one poll,
        // so the future is still in flight.
        let chunks_before = chunks.load(std::sync::atomic::Ordering::Relaxed);
        let mut wrote_chunk = false;
        for _ in 0..10_000 {
            assert!(
                future.as_mut().poll(&mut context).is_pending(),
                "the 64 MiB copy must still be in flight"
            );
            if chunks.load(std::sync::atomic::Ordering::Relaxed) > chunks_before {
                wrote_chunk = true;
                break;
            }
            blocking_pool_turn().await;
        }
        assert!(
            wrote_chunk,
            "the copy must have started writing (chunks_before={chunks_before}, now={}, part={:?})",
            chunks.load(std::sync::atomic::Ordering::Relaxed),
            std::fs::metadata(&part)
        );

        // Dropping the boxed future is what tonic does on request cancellation.
        drop(future);
        unregister_copy_hook(&part);
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }

        assert!(
            !part.exists(),
            "a cancelled copy must remove its .part temp"
        );
        assert!(
            !final_artifact.exists(),
            "a cancelled copy must not publish a final artifact"
        );
        assert_eq!(
            std::fs::metadata(&source).unwrap().len(),
            SOURCE_BYTES,
            "a cancelled copy must leave the source unchanged"
        );
    }

    /// #957: a cancelled restore must not leave a full-size `.restore-tmp`
    /// orphan. `restore_snapshot` previously used `tokio::fs::copy`, whose
    /// detached blocking copy kept running after the request future was
    /// dropped. Drive the REAL restore over a sparse 64 MiB snapshot, wait (by
    /// yielding, never sleeping) until it created the temp and copied a chunk,
    /// assert the poll is still `Pending`, then drop it: the temp must be gone,
    /// the live volume byte-identical, and the snapshot source untouched.
    #[tokio::test]
    async fn restore_snapshot_cancellation_removes_restore_tmp_and_keeps_source() {
        use std::future::Future;
        use std::task::{Context, Waker};

        const SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;
        const LIVE_CONTENT: &[u8] = b"live-volume-before-restore";

        // `tokio::fs` opens/reads/writes run on the blocking pool. Await a
        // no-op blocking task between polls so the test thread parks and lets
        // those tasks run; this is a scheduler turn, not a timing sleep.
        async fn blocking_pool_turn() {
            tokio::task::spawn_blocking(|| {})
                .await
                .expect("blocking pool join");
        }

        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let live = dir.path().join("vol.img");
        std::fs::write(&live, LIVE_CONTENT).unwrap();
        let snap = dir.path().join("vol-1-snap1.img");
        {
            let file = std::fs::File::create(&snap).unwrap();
            file.set_len(SNAPSHOT_BYTES).unwrap();
        }
        let restore_tmp = live.with_extension("img.restore-tmp");
        let chunks = register_copy_hook(&restore_tmp);

        let mut future =
            Box::pin(backend.restore_snapshot("vol-1", "local-vol-1-vol.img", "snap1"));
        let mut context = Context::from_waker(Waker::noop());

        // The first polls run the snapshot-existence probe and schedule the
        // blocking-pool source open; yield to let them run.
        let mut temp_created = false;
        for _ in 0..1_000 {
            assert!(
                future.as_mut().poll(&mut context).is_pending(),
                "the restore must not finish before cancellation"
            );
            if restore_tmp.exists() {
                temp_created = true;
                break;
            }
            blocking_pool_turn().await;
        }
        assert!(
            temp_created,
            "the restore must create its .restore-tmp temp"
        );

        // Advance until the copy loop processed a chunk and suspended at the
        // test-only yield, then cancel. 64 MiB cannot finish in one poll.
        let chunks_before = chunks.load(std::sync::atomic::Ordering::Relaxed);
        let mut wrote_chunk = false;
        for _ in 0..10_000 {
            assert!(
                future.as_mut().poll(&mut context).is_pending(),
                "the 64 MiB restore must still be in flight"
            );
            if chunks.load(std::sync::atomic::Ordering::Relaxed) > chunks_before {
                wrote_chunk = true;
                break;
            }
            blocking_pool_turn().await;
        }
        assert!(
            wrote_chunk,
            "the restore must have started writing (chunks_before={chunks_before}, now={}, temp={:?})",
            chunks.load(std::sync::atomic::Ordering::Relaxed),
            std::fs::metadata(&restore_tmp)
        );

        // Dropping the boxed future is what tonic does on request cancellation.
        drop(future);
        unregister_copy_hook(&restore_tmp);
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }

        assert!(
            !restore_tmp.exists(),
            "a cancelled restore must remove its .restore-tmp temp"
        );
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().ends_with(".restore-tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "a cancelled restore must not leave any *.restore-tmp entry: {leftovers:?}"
        );
        assert_eq!(
            std::fs::read(&live).unwrap(),
            LIVE_CONTENT,
            "a cancelled restore must leave the live volume unchanged"
        );
        assert_eq!(
            std::fs::metadata(&snap).unwrap().len(),
            SNAPSHOT_BYTES,
            "a cancelled restore must leave the snapshot source unchanged"
        );
    }

    /// #957: the success path publishes the snapshot over the live volume via
    /// the temp + atomic rename, preserves the source permission bits, and
    /// removes the temp. The directory assertion also proves no stray temp
    /// entries survive.
    #[tokio::test]
    async fn restore_snapshot_publishes_and_removes_the_temp() {
        use std::os::unix::fs::PermissionsExt;

        const SNAPSHOT_CONTENT: &[u8] = b"snapshot-payload-after-restore";

        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let live = dir.path().join("vol.img");
        std::fs::write(&live, b"stale-live-content").unwrap();
        std::fs::set_permissions(&live, std::fs::Permissions::from_mode(0o600)).unwrap();
        let snap = dir.path().join("vol-1-snap1.img");
        std::fs::write(&snap, SNAPSHOT_CONTENT).unwrap();
        std::fs::set_permissions(&snap, std::fs::Permissions::from_mode(0o640)).unwrap();

        backend
            .restore_snapshot("vol-1", "local-vol-1-vol.img", "snap1")
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(&live).unwrap(),
            SNAPSHOT_CONTENT,
            "restore must publish the snapshot content over the live volume"
        );
        let published = std::fs::metadata(&live).unwrap().permissions().mode() & 0o7777;
        assert_eq!(
            published, 0o640,
            "restore must preserve the snapshot source mode, got {published:o}"
        );
        assert!(
            !live.with_extension("img.restore-tmp").exists(),
            "a successful restore must remove its .restore-tmp temp"
        );

        let mut entries: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        assert_eq!(
            entries,
            vec!["vol-1-snap1.img".to_string(), "vol.img".to_string()],
            "restore must leave only the live volume and the snapshot source"
        );
    }

    #[tokio::test]
    async fn restore_snapshot_verified_publishes_identity_checked_snapshot() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let live = dir.path().join("vol-1.img");
        std::fs::write(&live, b"stale-live-content").unwrap();
        let snap = dir.path().join("vol-1-snap1.img");
        let identity = write_token_snapshot(&snap, b"verified-snapshot-content");
        std::fs::set_permissions(&snap, std::fs::Permissions::from_mode(0o640)).unwrap();

        backend
            .restore_snapshot_verified("vol-1", "local-vol-1-vol-1.img", "snap1", &identity)
            .await
            .expect("matching identity must restore the snapshot");

        assert_eq!(std::fs::read(&live).unwrap(), b"verified-snapshot-content");
        let published = std::fs::metadata(&live).unwrap().permissions().mode() & 0o7777;
        assert_eq!(published, 0o640);
        assert!(
            !live.with_extension("img.restore-tmp").exists(),
            "successful verified restore must remove its temp"
        );
        assert_eq!(
            std::fs::read(&snap).unwrap(),
            b"verified-snapshot-content",
            "verified restore must keep the snapshot source"
        );
        let file = open_local_snapshot(&snap).unwrap();
        assert_eq!(
            read_snapshot_identity_fd(file.as_raw_fd()).unwrap(),
            Some(identity),
            "restoring must not alter or consume the snapshot identity"
        );
    }

    #[tokio::test]
    async fn restore_snapshot_verified_creates_temp_exclusively_over_regular_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let live = dir.path().join("vol-1.img");
        let snap = dir.path().join("vol-1-snap1.img");
        std::fs::write(&live, b"live-before").unwrap();
        let identity = write_token_snapshot(&snap, b"snapshot-good");
        let restore_tmp = live.with_extension("img.restore-tmp");
        std::fs::write(&restore_tmp, b"stale-temp-bytes").unwrap();

        backend
            .restore_snapshot_verified("vol-1", "local-vol-1-vol-1.img", "snap1", &identity)
            .await
            .expect("stale regular temp must not block verified restore");

        assert_eq!(std::fs::read(&live).unwrap(), b"snapshot-good");
        assert!(
            !restore_tmp.exists(),
            "a successful restore must remove its temp after exclusive creation"
        );
        assert_eq!(
            std::fs::read(&snap).unwrap(),
            b"snapshot-good",
            "the snapshot source must remain intact"
        );
    }

    #[tokio::test]
    async fn restore_snapshot_verified_fails_closed_on_identity_and_hazards() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let live = dir.path().join("vol-1.img");
        let snap = dir.path().join("vol-1-snap1.img");
        let handle = "local-vol-1-vol-1.img";

        std::fs::write(&live, b"live-before").unwrap();
        let identity = write_token_snapshot(&snap, b"snapshot-good");

        // Wrong or empty expected identity refuses without touching live.
        for wrong in ["v1:wrong-identity", ""] {
            let result = backend
                .restore_snapshot_verified("vol-1", handle, "snap1", wrong)
                .await;
            assert!(
                matches!(result, Err(ChvError::Conflict { .. })),
                "wrong identity {wrong:?} must conflict: {result:?}"
            );
        }
        assert_eq!(std::fs::read(&live).unwrap(), b"live-before");

        // Snapshot with no identity token refuses (recreate the inode so no
        // stale xattr survives truncation).
        std::fs::remove_file(&snap).unwrap();
        std::fs::write(&snap, b"snapshot-unidentified").unwrap();
        let missing_identity = backend
            .restore_snapshot_verified("vol-1", handle, "snap1", &identity)
            .await;
        assert!(
            matches!(missing_identity, Err(ChvError::Conflict { .. })),
            "snapshot without identity must conflict: {missing_identity:?}"
        );
        assert_eq!(std::fs::read(&live).unwrap(), b"live-before");

        // A symlink planted at the snapshot name is refused, even if it points
        // at a token-bearing artifact.
        std::fs::remove_file(&snap).unwrap();
        let real = dir.path().join("real-snapshot.img");
        let real_identity = write_token_snapshot(&real, b"snapshot-from-symlink");
        std::os::unix::fs::symlink(&real, &snap).unwrap();
        let symlink_snapshot = backend
            .restore_snapshot_verified("vol-1", handle, "snap1", &real_identity)
            .await;
        assert!(
            matches!(symlink_snapshot, Err(ChvError::Conflict { .. })),
            "symlink snapshot must conflict: {symlink_snapshot:?}"
        );
        assert_eq!(std::fs::read(&live).unwrap(), b"live-before");

        // Restore a real token snapshot, then prove a symlink at the live
        // carrier path is refused rather than replaced through the link.
        std::fs::remove_file(&snap).unwrap();
        std::fs::write(&snap, b"snapshot-good").unwrap();
        let good_identity = write_token_snapshot(&snap, b"snapshot-good");
        let diverted = dir.path().join("diverted.img");
        std::fs::write(&diverted, b"diverted-sentinel").unwrap();
        std::fs::remove_file(&live).unwrap();
        std::os::unix::fs::symlink(&diverted, &live).unwrap();
        let symlink_live = backend
            .restore_snapshot_verified("vol-1", handle, "snap1", &good_identity)
            .await;
        assert!(
            matches!(symlink_live, Err(ChvError::Conflict { .. })),
            "symlink carrier must conflict: {symlink_live:?}"
        );
        assert_eq!(std::fs::read(&diverted).unwrap(), b"diverted-sentinel");
        std::fs::remove_file(&live).unwrap();
        std::fs::write(&live, b"live-before").unwrap();

        // A symlink planted at the restore temp name is never followed: the
        // redirected sentinel must stay untouched and the carrier unchanged.
        let temp_target = dir.path().join("temp-sentinel");
        std::fs::write(&temp_target, b"temp-sentinel").unwrap();
        let restore_tmp = live.with_extension("img.restore-tmp");
        std::os::unix::fs::symlink(&temp_target, &restore_tmp).unwrap();
        let symlink_temp = backend
            .restore_snapshot_verified("vol-1", handle, "snap1", &good_identity)
            .await;
        assert!(
            symlink_temp.is_err(),
            "symlink restore temp must be refused: {symlink_temp:?}"
        );
        assert_eq!(std::fs::read(&temp_target).unwrap(), b"temp-sentinel");
        assert_eq!(std::fs::read(&live).unwrap(), b"live-before");
        std::fs::remove_file(&restore_tmp).unwrap();

        // A hardlink planted at the restore temp name must never be
        // truncated or written through: the linked sentinel stays identical,
        // the stale link is unlinked, and restore uses a fresh exclusive temp.
        let hardlink_sentinel = dir.path().join("hardlink-sentinel");
        std::fs::write(&hardlink_sentinel, b"hardlink-sentinel").unwrap();
        std::fs::hard_link(&hardlink_sentinel, &restore_tmp).unwrap();
        backend
            .restore_snapshot_verified("vol-1", handle, "snap1", &good_identity)
            .await
            .expect("a stale regular temp link is safely replaced");
        assert_eq!(
            std::fs::read(&hardlink_sentinel).unwrap(),
            b"hardlink-sentinel",
            "restore must unlink, not truncate or write through, a pre-existing temp link"
        );
        assert_eq!(std::fs::read(&live).unwrap(), b"snapshot-good");
        assert!(
            !restore_tmp.exists(),
            "successful restore must remove its fresh temp"
        );
    }

    /// #540: a clone's backing file lands at the TARGET's carrier
    /// locator `{clone_id}.img` — the relative name every open path
    /// (the #513 create carrier's sized open, the post-#539 standalone
    /// attach, the #522 destroy) resolves under the runtime dir — NOT
    /// the pre-#540 `{source_id}-{clone_id}.img` no open path ever
    /// navigated (clone data was unreachable at attach and the #522
    /// delete reclaimed the wrong file). Red/green: reverting the dest
    /// composition fails the carrier assertion.
    #[tokio::test]
    async fn local_backend_prepare_clone_raw_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.img");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(&[0u8; 512]).unwrap();
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let handle = "local-vol-1-vol.img";
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        backend
            .prepare_clone("vol-1", handle, ownership, "clone1")
            .await
            .unwrap();

        // The clone's real data is at the target's carrier locator.
        let dest = dir.path().join("clone1.img");
        assert!(dest.exists());
        assert_eq!(std::fs::metadata(&dest).unwrap().len(), 512);
        // And the pre-#540 unreachable name is NOT minted.
        assert!(
            !dir.path().join("vol-1-clone1.img").exists(),
            "the pre-#540 `{{source}}-{{clone}}.img` name must not be minted"
        );
    }

    #[tokio::test]
    async fn local_backend_prepare_snapshot_missing_file_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        let res = backend
            .prepare_snapshot("vol-1", "local-vol-1-vol.img", ownership, "snap1")
            .await;
        assert!(matches!(res, Err(ChvError::NotFound { .. })));
    }

    #[tokio::test]
    async fn local_backend_prepare_snapshot_invalid_handle() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        let res = backend
            .prepare_snapshot("vol-1", "iscsi-vol-1-target", ownership, "snap1")
            .await;
        assert!(matches!(res, Err(ChvError::BackendUnavailable { .. })));
    }

    #[tokio::test]
    async fn local_backend_prepare_clone_missing_file_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        let res = backend
            .prepare_clone("vol-1", "local-vol-1-vol.img", ownership, "clone1")
            .await;
        assert!(matches!(res, Err(ChvError::NotFound { .. })));
    }

    #[tokio::test]
    async fn local_backend_prepare_clone_qcow2_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.qcow2");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(b"QFI\xfb").unwrap();
            f.write_all(&[0u8; 100]).unwrap();
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        let res = backend
            .prepare_clone("vol-1", "local-vol-1-vol.qcow2", ownership, "clone1")
            .await;
        assert!(matches!(
            res,
            Err(ChvError::SnapshotUnsupportedBackend { .. })
        ));
    }

    #[tokio::test]
    async fn local_backend_open_with_seed_and_size_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("seed.img");
        {
            let mut f = std::fs::File::create(&seed).unwrap();
            f.write_all(&[1u8; 512]).unwrap();
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("seed_from".to_string(), seed.to_string_lossy().to_string());
        options.insert("size_bytes".to_string(), "4096".to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "seeded.img".to_string(),
            options,
        };

        let export = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .unwrap();
        assert!(export.export_path.ends_with("seeded.img"));
        let meta = std::fs::metadata(dir.path().join("seeded.img")).unwrap();
        assert_eq!(meta.len(), 4096);
    }

    /// #953: an explicitly sized seed provisioning must never materialize more
    /// than the CP will record. A seed larger than the request is refused with
    /// a deterministic user error before any destination artifact exists.
    #[tokio::test]
    async fn local_backend_refuses_seed_larger_than_requested_size() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("oversized-seed.img");
        std::fs::write(&seed, vec![7u8; 8192]).unwrap();

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("seed_from".to_string(), seed.to_string_lossy().to_string());
        options.insert("size_bytes".to_string(), "4096".to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "undersized.img".to_string(),
            options,
        };

        let err = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .expect_err("a seed larger than size_bytes must be refused");
        match &err {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "size_bytes");
                assert!(
                    reason.contains("4096") && reason.contains("8192"),
                    "the refusal must name both sizes: {reason}"
                );
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
        assert_eq!(err.error_code(), chv_errors::ErrorCode::INVALID_ARGUMENT);

        assert_eq!(
            dir_entries(dir.path()),
            vec!["oversized-seed.img".to_string()],
            "a refused raw seed provisioning must leave exactly the seed source: \
             no final artifact, no `.part`, no stray temp"
        );
    }

    /// #953: a seed exactly at the requested size is accepted without growing,
    /// so the artifact length is still exactly `size_bytes`.
    #[tokio::test]
    async fn local_backend_accepts_seed_equal_to_requested_size() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("equal-seed.img");
        std::fs::write(&seed, vec![3u8; 4096]).unwrap();

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("seed_from".to_string(), seed.to_string_lossy().to_string());
        options.insert("size_bytes".to_string(), "4096".to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "equal.img".to_string(),
            options,
        };

        backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .unwrap();
        assert_eq!(
            std::fs::metadata(dir.path().join("equal.img"))
                .unwrap()
                .len(),
            4096,
            "an equal-sized seed must materialize at exactly size_bytes"
        );
    }

    #[tokio::test]
    async fn local_backend_rejects_invalid_size_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("size_bytes".to_string(), "abc".to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "bad-size.img".to_string(),
            options,
        };

        let err = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .unwrap_err();
        assert!(matches!(err, ChvError::InvalidArgument { .. }));
    }

    #[tokio::test]
    async fn local_backend_seed_qcow2_triggers_conversion() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("seed-qcow2.img");

        // Create a valid minimal qcow2 file so qemu-img convert succeeds.
        // Its virtual size matches the requested 4096-byte capacity: an
        // undersized request is now refused by #953, while conversion itself
        // keeps its existing semantics.
        let qemu_img_ok = std::process::Command::new("qemu-img")
            .args(["create", "-f", "qcow2"])
            .arg(&seed)
            .arg("4096")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if !qemu_img_ok {
            // Write qcow2 magic so detect_kind sees it as qcow2; qemu-img
            // is missing so convert_qcow2_to_raw will return BackendUnavailable.
            std::fs::write(&seed, b"QFI\xfb").unwrap();
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("seed_from".to_string(), seed.to_string_lossy().to_string());
        options.insert("size_bytes".to_string(), "4096".to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "qcow2-seeded.img".to_string(),
            options,
        };

        let result = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await;

        if qemu_img_ok {
            let export = result.unwrap();
            assert_eq!(export.export_kind, "raw");
            assert_eq!(
                std::fs::metadata(&export.export_path).unwrap().len(),
                4096,
                "a converted seed at the requested size must materialize at exactly size_bytes"
            );
        } else {
            let err = result.unwrap_err();
            match err {
                ChvError::BackendUnavailable { reason, .. } => {
                    assert!(
                        reason.contains("qemu-img"),
                        "error should mention qemu-img: {}",
                        reason
                    );
                }
                other => panic!("expected BackendUnavailable, got {:?}", other),
            }
        }
    }

    /// #984: a declared qcow2 volume with no existing file is refused
    /// before any filesystem side effect. stord never creates a sparse raw
    /// file under a qcow2 declaration, so the volume directory (not just
    /// the final path) must stay untouched.
    #[tokio::test]
    async fn local_backend_refuses_declared_qcow2_with_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("image_type".to_string(), "qcow2".to_string());
        options.insert("size_bytes".to_string(), "4096".to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "declared-qcow2.img".to_string(),
            options,
        };

        let error = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .expect_err("a declared qcow2 must not be materialised raw");
        match &error {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "image_type");
                assert!(reason.contains("qcow2"), "{reason}");
                assert!(
                    reason.contains("declared-qcow2.img"),
                    "the refusal must name the missing path: {reason}"
                );
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
        assert_eq!(error.error_code(), chv_errors::ErrorCode::INVALID_ARGUMENT);
        assert_eq!(
            dir_entries(dir.path()),
            Vec::<String>::new(),
            "a refused declared qcow2 must create no file and no parent directory"
        );
    }

    /// #984: a declared qcow2 whose existing artifact is not qcow2 is a
    /// typed refusal at stord, carrying the code the operation needs.
    #[tokio::test]
    async fn local_backend_refuses_declared_qcow2_with_a_raw_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("declared-qcow2.img");
        std::fs::write(&path, vec![0u8; 4096]).unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("image_type".to_string(), "qcow2".to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "declared-qcow2.img".to_string(),
            options,
        };

        let error = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .expect_err("a raw artifact cannot satisfy a declared qcow2");
        match &error {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "image_type");
                assert!(reason.contains("qcow2"), "{reason}");
                assert!(reason.contains("raw"), "{reason}");
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            4096,
            "a refused open must not rewrite the existing artifact"
        );
    }

    /// #984: a declared raw volume keeps the existing seed-conversion
    /// semantics — the conversion output is raw, so the declaration is
    /// satisfied.
    #[tokio::test]
    async fn local_backend_declared_raw_converts_a_qcow2_seed() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("declared-raw-seed.img");
        let qemu_img_ok = std::process::Command::new("qemu-img")
            .args(["create", "-f", "qcow2"])
            .arg(&seed)
            .arg("4096")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !qemu_img_ok {
            return;
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("image_type".to_string(), "raw".to_string());
        options.insert("seed_from".to_string(), seed.to_string_lossy().to_string());
        options.insert("size_bytes".to_string(), "4096".to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "declared-raw.img".to_string(),
            options,
        };

        let export = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .expect("a declared raw seed must still convert");
        assert_eq!(export.export_kind, "raw");
        assert_eq!(std::fs::metadata(&export.export_path).unwrap().len(), 4096);
    }

    /// #984: an undeclared missing path keeps today's sparse raw creation,
    /// and an undeclared qcow2 seed keeps autodetect + conversion (also
    /// covered by `local_backend_seed_qcow2_triggers_conversion`).
    #[tokio::test]
    async fn local_backend_undeclared_missing_file_stays_sparse_raw() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("size_bytes".to_string(), "8192".to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "autodetect.img".to_string(),
            options,
        };

        let export = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .unwrap();
        assert_eq!(export.export_kind, "raw");
        assert_eq!(std::fs::metadata(&export.export_path).unwrap().len(), 8192);
    }

    /// #984: an unknown declared value for a non-nfs class is the same typed
    /// refusal the nfs locator already produces.
    #[tokio::test]
    async fn local_backend_refuses_an_unknown_declared_image_type() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("image_type".to_string(), "vmdk".to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "unknown.img".to_string(),
            options,
        };

        let error = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .expect_err("an unknown declaration must not be guessed");
        match &error {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "image_type");
                assert!(reason.contains("vmdk"), "{reason}");
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
        assert_eq!(
            dir_entries(dir.path()),
            Vec::<String>::new(),
            "an unknown declaration must refuse before creating anything"
        );
    }

    /// #953: a qcow2 seed is measured by the raw length its conversion would
    /// produce (the virtual size), not by the much smaller qcow2 container.
    /// A request above the container but below the virtual size is refused
    /// before conversion/copy.
    #[tokio::test]
    async fn local_backend_refuses_qcow2_seed_larger_than_requested_size() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("oversized-qcow2-seed.img");
        let qemu_img_ok = std::process::Command::new("qemu-img")
            .args(["create", "-f", "qcow2"])
            .arg(&seed)
            .arg("4M")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !qemu_img_ok {
            return;
        }
        let container_len = std::fs::metadata(&seed).unwrap().len();
        assert!(
            container_len < 1024 * 1024,
            "the qcow2 container must stay below the requested size for this test to be meaningful"
        );

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("seed_from".to_string(), seed.to_string_lossy().to_string());
        options.insert("size_bytes".to_string(), "1048576".to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "undersized-qcow2.img".to_string(),
            options,
        };

        let err = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .expect_err("the qcow2 virtual size exceeds the request");
        assert!(matches!(
            err,
            ChvError::InvalidArgument { ref field, .. } if field == "size_bytes"
        ));
        assert_eq!(
            dir_entries(dir.path()),
            vec!["oversized-qcow2-seed.img".to_string()],
            "a refused qcow2 seed provisioning must leave exactly the seed source: \
             no final artifact, no `.raw` conversion temp, no `.part`"
        );
    }

    /// #953 MINOR 2: an absent `size_bytes` keeps the historical behaviour even
    /// when the seed's materialized length exceeds the 10 GiB
    /// `DEFAULT_SPARSE_SIZE_BYTES`. `parse_size_bytes` still yields the
    /// default, but the grow step is grow-only (`if len < size_bytes`), so a
    /// larger seed is never shrunk: the artifact ends at the seed's
    /// materialized length (`DEFAULT_SPARSE_SIZE_BYTES + 1 MiB` here), not at
    /// the default. A qcow2 seed keeps this cheap (tiny container, sparse raw
    /// conversion output). Skipped only where `qemu-img` is absent; CI installs
    /// `qemu-utils` so the required job runs it.
    #[tokio::test]
    async fn local_backend_seed_without_size_bytes_keeps_grow_only_behaviour() {
        const SEED_MATERIALIZED_BYTES: u64 = DEFAULT_SPARSE_SIZE_BYTES + 1024 * 1024;

        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("large-sparse-seed.img");
        let qemu_img_ok = std::process::Command::new("qemu-img")
            .args(["create", "-f", "qcow2"])
            .arg(&seed)
            .arg(SEED_MATERIALIZED_BYTES.to_string())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !qemu_img_ok {
            return;
        }
        assert!(
            std::fs::metadata(&seed).unwrap().len() < 1024 * 1024,
            "the qcow2 container must stay tiny for this test to be cheap"
        );

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("seed_from".to_string(), seed.to_string_lossy().to_string());
        // Deliberately no `size_bytes`: the historical sizeless-seed shape.
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: "no-size-seeded.img".to_string(),
            options,
        };

        let export = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await
            .expect("an absent size_bytes must not refuse a seed larger than the default");
        assert_eq!(export.export_kind, "raw");
        assert_eq!(
            std::fs::metadata(&export.export_path).unwrap().len(),
            SEED_MATERIALIZED_BYTES,
            "grow-only must keep the seed's larger materialized length, not shrink to the 10 GiB default"
        );
        assert_eq!(
            dir_entries(dir.path()),
            vec![
                "large-sparse-seed.img".to_string(),
                "no-size-seeded.img".to_string(),
            ],
            "the accepted seed must materialize exactly one artifact and no conversion temp"
        );
    }

    // --- Phase 2.1-2.2 unit tests ---

    #[tokio::test]
    async fn read_write_block_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.img");
        {
            let f = std::fs::File::create(&path).unwrap();
            f.set_len(4096).unwrap();
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let handle = "local-vol-rw-vol.img";
        let data = b"hello world padded to fill";

        // Write at offset 512
        backend
            .write_block("vol-rw", handle, 512, data)
            .await
            .unwrap();

        // Read back
        let got = backend
            .read_block("vol-rw", handle, 512, data.len() as u64)
            .await
            .unwrap();
        assert_eq!(got, data);
    }

    #[tokio::test]
    async fn create_receiving_volume() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());

        let export = backend
            .create_receiving_volume("rcv-vol-1", 8192, "raw")
            .await
            .unwrap();

        assert_eq!(export.export_kind, "raw");
        assert!(export.export_path.ends_with("rcv-vol-1.img"));
        assert_eq!(export.attachment_handle, "local-rcv-vol-1-rcv-vol-1.img");

        let meta = std::fs::metadata(&export.export_path).unwrap();
        assert_eq!(meta.len(), 8192);
    }

    #[tokio::test]
    async fn create_receiving_volume_refuses_existing_path() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());

        backend
            .create_receiving_volume("rcv-vol-1", 8192, "raw")
            .await
            .unwrap();

        // A second creation for the same id must fail instead of silently
        // truncating the existing file.
        let err = backend
            .create_receiving_volume("rcv-vol-1", 8192, "raw")
            .await
            .unwrap_err();
        assert!(matches!(err, ChvError::InvalidArgument { .. }));

        let meta = std::fs::metadata(dir.path().join("rcv-vol-1.img")).unwrap();
        assert_eq!(meta.len(), 8192);
    }

    #[tokio::test]
    async fn create_receiving_volume_rejects_traversal_ids() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());

        for bad_id in ["../escape", "a/b", "a\\b", "..", "a..b"] {
            let err = backend
                .create_receiving_volume(bad_id, 8192, "raw")
                .await
                .unwrap_err();
            assert!(
                matches!(err, ChvError::InvalidArgument { .. }),
                "volume_id {bad_id:?} should be rejected, got {err:?}"
            );
        }

        // Nothing may have been created outside runtime_dir.
        assert!(!dir.path().parent().unwrap().join("escape.img").exists());
    }

    #[tokio::test]
    async fn volume_size_returns_correct_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sized.img");
        {
            let f = std::fs::File::create(&path).unwrap();
            f.set_len(16384).unwrap();
        }

        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let handle = "local-sz-vol-sized.img";
        let size = backend.volume_size("sz-vol", handle).await.unwrap();
        assert_eq!(size, 16384);
    }

    /// E08 (D-E08-4): `sync_volume` resolves the backing file *from the
    /// handle* (the only way the copy path can name the temp), fsyncs it and
    /// its parent directory, and reports a typed `Io` error when the handle
    /// points at an absent path.
    #[tokio::test]
    async fn sync_volume_opens_by_handle_and_types_a_missing_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("durable.img");
        std::fs::write(&path, b"durable bytes").unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());

        backend
            .sync_volume("sync-vol", "local-sync-vol-durable.img")
            .await
            .expect("an existing file must sync file and parent directory");

        let missing = backend
            .sync_volume("sync-vol", "local-sync-vol-not-there.img")
            .await
            .expect_err("a missing path must be a typed error, not a silent success");
        assert!(
            matches!(missing, ChvError::Io { ref path, .. } if path.ends_with("not-there.img")),
            "expected ChvError::Io naming the path, got {missing:?}"
        );

        // A handle minted by another volume/backend must be refused before any
        // filesystem access, exactly like the other handle-based primitives.
        let foreign = backend
            .sync_volume("sync-vol", "local-other-vol-durable.img")
            .await
            .expect_err("a foreign handle must be refused");
        assert!(matches!(foreign, ChvError::BackendUnavailable { .. }));
    }

    /// E08: the lighter-weight read-block path stays unchanged (no per-chunk
    /// fsync); only `sync_volume` makes the file durable.
    #[tokio::test]
    async fn write_block_does_not_imply_durability() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hot-path.img");
        {
            let f = std::fs::File::create(&path).unwrap();
            f.set_len(4096).unwrap();
        }
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        backend
            .write_block("hot-vol", "local-hot-vol-hot-path.img", 0, b"chunk")
            .await
            .unwrap();
        // The write is visible to a new reader (page cache) without any call
        // to `sync_volume`: durability is an explicit, once-per-copy step.
        assert_eq!(&std::fs::read(&path).unwrap()[..5], b"chunk");
    }

    // --- Dirty tracking tests ---

    async fn open_tracked_volume(
        dir: &std::path::Path,
        volume_id: &str,
        name: &str,
        size_bytes: u64,
    ) -> (LocalFileBackend, String) {
        let backend = LocalFileBackend::new(dir.to_path_buf());
        let mut options = std::collections::HashMap::new();
        options.insert("size_bytes".to_string(), size_bytes.to_string());
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: name.to_string(),
            options,
        };
        let export = backend
            .open(volume_id, &locator, &DevicePolicy::default())
            .await
            .unwrap();
        (backend, export.attachment_handle)
    }

    #[tokio::test]
    async fn dirty_tracking_not_found_before_enable_and_empty_after() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, handle) =
            open_tracked_volume(dir.path(), "vol-1", "tracked.img", 8_388_608).await;

        // Without enabling, the snapshot call reports NotFound.
        let before = backend
            .snapshot_and_clear_dirty_bitmap("vol-1", &handle)
            .await;
        assert!(matches!(before, Err(ChvError::NotFound { .. })));

        backend
            .enable_dirty_tracking("vol-1", &handle, 8_388_608)
            .await
            .unwrap();

        // After enabling, a freshly opened volume returns an empty bitmap
        // (not NotFound) so migration dirty-sync rounds can proceed.
        let bitmap = backend
            .snapshot_and_clear_dirty_bitmap("vol-1", &handle)
            .await
            .unwrap();
        assert!(!bitmap.is_empty());
        assert!(bitmap.iter().all(|&b| b == 0));
    }

    /// #394 Option A: the write canary probe reports a `FileStat`
    /// fingerprint for an open volume, and the fingerprint moves when
    /// the backing file is written — including through a file
    /// descriptor stord never handed out (simulated here by a plain
    /// `std::fs::write`, the same write path the hypervisor's image
    /// writes take).
    #[tokio::test]
    async fn write_canary_probe_reports_file_stat_and_moves_on_write() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, handle) =
            open_tracked_volume(dir.path(), "vol-1", "canary.img", 8_388_608).await;

        let baseline = backend.write_canary_probe("vol-1", &handle).await.unwrap();
        assert_eq!(
            baseline.capability,
            WriteCanaryCapability::FileStat,
            "local backend must report a FileStat canary"
        );

        // An out-of-band write to the backing file (not via stord's
        // write_block — this is the write path the dirty bitmap cannot
        // see) must move the fingerprint. In-place, no truncate: a
        // guest write never changes the file's size, so the trip must
        // come from mtime/ctime, exactly as in production.
        std::thread::sleep(std::time::Duration::from_millis(2));
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .open(dir.path().join("canary.img"))
                .unwrap();
            f.seek(SeekFrom::Start(1024)).unwrap();
            f.write_all(&[0x42u8; 512]).unwrap();
            f.sync_all().unwrap();
        }
        let after = backend.write_canary_probe("vol-1", &handle).await.unwrap();
        assert!(
            !baseline.stat_matches(&after),
            "an out-of-band write must trip the file-stat canary"
        );

        // Re-probing without further writes is stable (the sender's own
        // reads must not trip the canary: atime is not sampled).
        let again = backend.write_canary_probe("vol-1", &handle).await.unwrap();
        assert!(
            after.stat_matches(&again),
            "re-probing an unwritten file must be stable"
        );
    }

    /// The canary probe fails closed for a handle this backend does not
    /// own — never a silent Unavailable, which would disarm the canary.
    #[tokio::test]
    async fn write_canary_probe_rejects_foreign_handle() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let err = backend
            .write_canary_probe("vol-1", "local-other-unknown.img")
            .await
            .unwrap_err();
        assert!(
            matches!(err, ChvError::BackendUnavailable { .. }),
            "foreign handle must be rejected, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn dirty_tracking_marks_written_block_and_snapshot_clears() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, handle) =
            open_tracked_volume(dir.path(), "vol-1", "tracked.img", 8_388_608).await;
        backend
            .enable_dirty_tracking("vol-1", &handle, 8_388_608)
            .await
            .unwrap();

        // Write inside the second 4 MiB block (block index 1 -> byte 0, bit 1).
        let offset = DIRTY_TRACKING_BLOCK_SIZE + 1024;
        backend
            .write_block("vol-1", &handle, offset, &[0xAAu8; 512])
            .await
            .unwrap();

        let bitmap = backend
            .snapshot_and_clear_dirty_bitmap("vol-1", &handle)
            .await
            .unwrap();
        assert_eq!(bitmap, vec![0b0000_0010]);

        // The snapshot call atomically cleared the bitmap.
        let after = backend
            .snapshot_and_clear_dirty_bitmap("vol-1", &handle)
            .await
            .unwrap();
        assert_eq!(after, vec![0]);
    }

    #[tokio::test]
    async fn dirty_tracking_rejects_out_of_range_write() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, handle) = open_tracked_volume(dir.path(), "vol-1", "tracked.img", 4096).await;
        backend
            .enable_dirty_tracking("vol-1", &handle, 4096)
            .await
            .unwrap();

        let res = backend
            .write_block("vol-1", &handle, 3000, &[0u8; 2000])
            .await;
        assert!(matches!(res, Err(ChvError::InvalidArgument { .. })));

        // The rejected write must not have extended the volume file.
        let meta = std::fs::metadata(dir.path().join("tracked.img")).unwrap();
        assert_eq!(meta.len(), 4096);
    }

    #[tokio::test]
    async fn dirty_tracking_resize_updates_bounds_and_grows_bitmap() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, handle) = open_tracked_volume(dir.path(), "vol-1", "tracked.img", 4096).await;
        backend
            .enable_dirty_tracking("vol-1", &handle, 4096)
            .await
            .unwrap();

        // Before resize, a write past the old end is rejected.
        let res = backend
            .write_block("vol-1", &handle, 4096, &[0u8; 512])
            .await;
        assert!(matches!(res, Err(ChvError::InvalidArgument { .. })));

        // Grow to 10 blocks (40 MiB -> 2 bitmap bytes).
        let new_size = 10 * DIRTY_TRACKING_BLOCK_SIZE;
        backend.resize("vol-1", &handle, new_size).await.unwrap();

        // A write into block 8 is now in range and marks byte 1, bit 0.
        let offset = 8 * DIRTY_TRACKING_BLOCK_SIZE + 64;
        backend
            .write_block("vol-1", &handle, offset, &[0xBBu8; 512])
            .await
            .unwrap();

        let bitmap = backend
            .snapshot_and_clear_dirty_bitmap("vol-1", &handle)
            .await
            .unwrap();
        assert_eq!(bitmap, vec![0, 0b0000_0001]);
    }

    #[tokio::test]
    async fn dirty_tracking_enable_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, handle) =
            open_tracked_volume(dir.path(), "vol-1", "tracked.img", 8_388_608).await;
        backend
            .enable_dirty_tracking("vol-1", &handle, 8_388_608)
            .await
            .unwrap();

        backend
            .write_block("vol-1", &handle, 0, &[0xCCu8; 512])
            .await
            .unwrap();

        // A redundant enable (idempotent re-open) must not reset dirty bits.
        backend
            .enable_dirty_tracking("vol-1", &handle, 8_388_608)
            .await
            .unwrap();

        let bitmap = backend
            .snapshot_and_clear_dirty_bitmap("vol-1", &handle)
            .await
            .unwrap();
        assert_eq!(bitmap, vec![0b0000_0001]);
    }

    #[tokio::test]
    async fn dirty_tracking_rejects_oversized_volume() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, handle) = open_tracked_volume(dir.path(), "vol-1", "tracked.img", 4096).await;

        let res = backend
            .enable_dirty_tracking("vol-1", &handle, MAX_DIRTY_TRACKING_VOLUME_SIZE_BYTES + 1)
            .await;
        assert!(matches!(res, Err(ChvError::InvalidArgument { .. })));
    }

    #[tokio::test]
    async fn close_evicts_dirty_tracker() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, handle) =
            open_tracked_volume(dir.path(), "vol-1", "tracked.img", 8_388_608).await;
        backend
            .enable_dirty_tracking("vol-1", &handle, 8_388_608)
            .await
            .unwrap();

        backend.close("vol-1", &handle).await.unwrap();

        let res = backend
            .snapshot_and_clear_dirty_bitmap("vol-1", &handle)
            .await;
        assert!(matches!(res, Err(ChvError::NotFound { .. })));
    }

    #[tokio::test]
    async fn dirty_tracking_reenable_updates_bounds_and_keeps_dirty_bits() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, handle) = open_tracked_volume(dir.path(), "vol-1", "tracked.img", 4096).await;
        backend
            .enable_dirty_tracking("vol-1", &handle, 2 * DIRTY_TRACKING_BLOCK_SIZE)
            .await
            .unwrap();

        // Dirty block 0 under the original (small) bound.
        backend
            .write_block("vol-1", &handle, 0, &[0xCCu8; 512])
            .await
            .unwrap();

        // A trigger-time re-enable with a grown size must update the bounds
        // (healing out-of-band resizes) without clearing the dirty bit.
        let new_size = 10 * DIRTY_TRACKING_BLOCK_SIZE;
        backend
            .enable_dirty_tracking("vol-1", &handle, new_size)
            .await
            .unwrap();

        // A write into block 8 would have been out of range before the
        // re-enable; now it must be accepted and marked (byte 1, bit 0).
        let offset = 8 * DIRTY_TRACKING_BLOCK_SIZE + 64;
        backend
            .write_block("vol-1", &handle, offset, &[0xDDu8; 512])
            .await
            .unwrap();

        let bitmap = backend
            .snapshot_and_clear_dirty_bitmap("vol-1", &handle)
            .await
            .unwrap();
        assert_eq!(bitmap, vec![0b0000_0001, 0b0000_0001]);
    }

    // ============================================================
    // #522 PR 1 (DP3/DP4) — the destroy primitive, local semantics
    // ============================================================

    fn carrier_locator(name: &str) -> BackendLocator {
        // The create carrier's DP4 locator shape: the RELATIVE
        // `{volume_id}.img` resolved against the backend's runtime dir.
        BackendLocator {
            backend_class: "local".to_string(),
            locator: format!("{}.img", name),
            options: Default::default(),
        }
    }

    #[tokio::test]
    async fn local_backend_destroy_removes_the_file_and_is_idempotent() {
        // #522 DP3: destroy unlinks the backing file at the carrier
        // locator, and a destroy of an ALREADY-GONE file is Ok(()) —
        // the idempotency contract PR 2's crash-redrive/retry story
        // depends on (a replayed delete must never manufacture a
        // failure on the absent artifact).
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let img = dir.path().join("vol-del.img");
        std::fs::write(&img, b"payload").unwrap();

        backend
            .destroy("vol-del", &carrier_locator("vol-del"))
            .await
            .unwrap();
        assert!(!img.exists(), "the backing file must be unlinked");

        // Idempotent: the absent case is a success, not NotFound.
        backend
            .destroy("vol-del", &carrier_locator("vol-del"))
            .await
            .unwrap();
        assert!(!img.exists());
    }

    #[tokio::test]
    async fn local_backend_destroy_removes_exact_partial_and_conversion_residue() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let img = dir.path().join("vol-part.img");
        let part = dir.path().join(".vol-part.img.4242.part");
        let convert = dir.path().join("vol-part.img.raw");
        let unrelated = dir.path().join("other.img");
        let unrelated_temp = dir.path().join(".vol-part.img.4242.tmp");
        std::fs::write(&img, b"partial carrier").unwrap();
        std::fs::write(&part, b"partial publish").unwrap();
        std::fs::write(&convert, b"partial conversion").unwrap();
        std::fs::write(&unrelated, b"unrelated").unwrap();
        std::fs::write(&unrelated_temp, b"unrelated temp").unwrap();

        backend
            .destroy("vol-part", &carrier_locator("vol-part"))
            .await
            .unwrap();
        assert!(!img.exists(), "the exact-locator carrier must be removed");
        assert!(
            !part.exists(),
            "the exact-locator publisher .part must be removed"
        );
        assert!(
            !convert.exists(),
            "the exact-locator conversion temp must be removed"
        );
        assert!(
            unrelated.exists(),
            "destroy must not widen beyond the exact destroy locator"
        );
        assert!(
            unrelated_temp.exists(),
            "only the exact publisher .part shape is residue"
        );

        // Residue-only create failure: the carrier itself is absent, but the
        // exact partial artifacts still converge through idempotent destroy.
        let residue_part = dir.path().join(".vol-residue.img.99.part");
        let residue_convert = dir.path().join("vol-residue.img.raw");
        std::fs::write(&residue_part, b"partial publish").unwrap();
        std::fs::write(&residue_convert, b"partial conversion").unwrap();
        backend
            .destroy("vol-residue", &carrier_locator("vol-residue"))
            .await
            .unwrap();
        assert!(!residue_part.exists());
        assert!(!residue_convert.exists());
    }

    #[tokio::test]
    async fn local_backend_destroy_leaves_the_bare_id_stray_file_alone() {
        // #522 DP4 (the #533 disclosure): a standalone local volume
        // that was ever attached carries a SECOND stray file at
        // `runtime_dir/{volume_id}` (the attach path's bare-id default,
        // create-on-open at the sparse default size). The destroy
        // targets the CARRIER locator only — chasing the stray file
        // would hard-code the attach surface's bug into the reclaim
        // contract. The stray file is #533's to fix; this pins that
        // destroy does not widen.
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let stray = dir.path().join("vol-del");
        std::fs::write(&stray, b"stray attach-path artifact").unwrap();

        backend
            .destroy("vol-del", &carrier_locator("vol-del"))
            .await
            .unwrap();
        assert!(
            stray.exists(),
            "the bare-id stray file (#533) must survive the destroy"
        );
    }

    #[tokio::test]
    async fn local_backend_destroy_rejects_wrong_class() {
        // The class gate mirrors open's: a local backend must not act
        // on a foreign class's locator (the removal path deserves the
        // same boundary the write path has).
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let res = backend
            .destroy(
                "vol-1",
                &BackendLocator {
                    backend_class: "lvm".to_string(),
                    locator: "vol-1.img".to_string(),
                    options: Default::default(),
                },
            )
            .await;
        assert!(matches!(res, Err(ChvError::BackendUnavailable { .. })));
    }

    // ---- E07.2a: the `nfs` class on LocalFileBackend ----

    const NFS_TEST_FSID: &str = "00000000000000ab";

    fn nfs_locator(mount: &Path, locator_path: &Path) -> BackendLocator {
        BackendLocator {
            backend_class: "nfs".to_string(),
            locator: locator_path.to_string_lossy().into_owned(),
            options: [
                (
                    "nfs_mount_path".to_string(),
                    mount.to_string_lossy().into_owned(),
                ),
                ("nfs_fsid".to_string(), NFS_TEST_FSID.to_string()),
                ("image_type".to_string(), "raw".to_string()),
                ("migratable".to_string(), "false".to_string()),
            ]
            .into_iter()
            .collect(),
        }
    }

    fn invalid_argument_field(error: ChvError) -> String {
        match error {
            ChvError::InvalidArgument { field, .. } => field,
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
    }

    fn backend_unavailable_reason(error: ChvError) -> (String, String) {
        match error {
            ChvError::BackendUnavailable { backend, reason } => (backend, reason),
            other => panic!("expected BackendUnavailable, got {other:?}"),
        }
    }

    #[test]
    fn class_gate_serves_local_spellings_and_nfs_only() {
        for class in ["local", "local-file", "localdisk", "nfs"] {
            assert!(
                class_is_served_by_local_backend(class),
                "{class} must be served"
            );
        }
        for class in ["iscsi", "lvm", "ceph", ""] {
            assert!(
                !class_is_served_by_local_backend(class),
                "{class} must be refused"
            );
        }
    }

    /// E08: the copy path re-runs the export fence through `verify_export`.
    /// A matching `(fstype, fsid)` passes; a replaced mount is refused before
    /// anything is written through it.
    #[tokio::test]
    async fn verify_export_checks_fstype_and_fsid_for_nfs() {
        let dir = tempfile::tempdir().unwrap();
        let locator = nfs_locator(dir.path(), &dir.path().join("vol.img"));

        let matching = LocalFileBackend::new(dir.path().to_path_buf())
            .with_nfs_statfs(|_| Ok((NFS_SUPER_MAGIC as i64, 0xab_u64)));
        matching
            .verify_export(&locator)
            .await
            .expect("a matching export must pass");

        let wrong_fstype = LocalFileBackend::new(dir.path().to_path_buf())
            .with_nfs_statfs(|_| Ok((0xef53_i64, 0xab_u64)));
        let (backend, reason) = backend_unavailable_reason(
            wrong_fstype
                .verify_export(&locator)
                .await
                .expect_err("a local filesystem is not the export"),
        );
        assert_eq!(backend, "nfs");
        assert!(
            reason.starts_with("NFS_EXPORT_UNMOUNTED:"),
            "unexpected reason: {reason}"
        );

        let wrong_fsid = LocalFileBackend::new(dir.path().to_path_buf())
            .with_nfs_statfs(|_| Ok((NFS_SUPER_MAGIC as i64, 0xcd_u64)));
        assert!(
            wrong_fsid.verify_export(&locator).await.is_err(),
            "a replaced export has a different fsid"
        );
    }

    /// E08: a copy source is opened with `create_if_missing=false`, so a
    /// volume that vanished must fail instead of being reseeded as zeros and
    /// copied as if it were real data.
    #[tokio::test]
    async fn open_without_create_refuses_a_missing_source() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let missing = dir.path().join("missing.img");
        let mut locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: missing.to_string_lossy().into_owned(),
            options: Default::default(),
        };
        locator
            .options
            .insert("create_if_missing".to_string(), "false".to_string());

        let result = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await;
        match result {
            Err(ChvError::NotFound { .. }) => {}
            Err(other) => panic!("expected NotFound, got {other}"),
            Ok(_) => panic!("a missing no-create source must not be opened"),
        }
        assert!(
            !missing.exists(),
            "the failed open must not create the file"
        );
    }

    #[tokio::test]
    async fn nfs_class_is_accepted_by_open_and_reaches_the_export_fence() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let locator = nfs_locator(dir.path(), &dir.path().join("vol.img"));

        let result = backend
            .open("vol-1", &locator, &DevicePolicy::default())
            .await;

        // The class gate accepted `nfs`; the temp dir is not an NFS mount,
        // so the next failure is the export fence, never the class gate.
        let (backend_name, reason) = backend_unavailable_reason(result.unwrap_err());
        assert_eq!(backend_name, "nfs");
        assert!(
            reason.starts_with("NFS_EXPORT_UNMOUNTED:"),
            "unexpected reason: {reason}"
        );
    }

    /// E07.2c: the `nfs` destroy matrix. The export fence is injectable
    /// (fake `statfs`) so the decision logic is pinned without an NFS
    /// server; production passes `statfs_export`.
    fn nfs_verified(_path: &Path) -> std::io::Result<(i64, u64)> {
        Ok((NFS_SUPER_MAGIC as i64, 0xab))
    }

    #[tokio::test]
    async fn nfs_destroy_with_options_and_verified_export_unlinks() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let file = mount.join("vol-1.img");
        std::fs::write(&file, b"tenant data").unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let locator = nfs_locator(&mount, &file);

        backend
            .destroy_impl("vol-1", &locator, nfs_verified)
            .await
            .unwrap();

        assert!(!file.exists(), "a verified export's file must be unlinked");
    }

    #[tokio::test]
    async fn nfs_destroy_without_options_is_refused_and_keeps_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let file = mount.join("vol-1.img");
        std::fs::write(&file, b"tenant data").unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut locator = nfs_locator(&mount, &file);
        locator.options.clear();

        let error = backend
            .destroy_impl("vol-1", &locator, nfs_verified)
            .await
            .expect_err("a destroy without the export identity must be refused");
        let (field, reason) = match error {
            ChvError::InvalidArgument { field, reason } => (field, reason),
            other => panic!("expected InvalidArgument, got {other:?}"),
        };
        assert_eq!(field, "nfs");
        assert!(
            reason.contains("export identity option contract"),
            "the refusal must name the missing contract: {reason}"
        );
        assert!(file.exists(), "a refused destroy must not unlink anything");
    }

    #[tokio::test]
    async fn nfs_destroy_requires_every_option_in_the_contract() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let file = mount.join("vol-1.img");
        std::fs::write(&file, b"tenant data").unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());

        for key in ["nfs_mount_path", "nfs_fsid", "image_type", "migratable"] {
            let mut locator = nfs_locator(&mount, &file);
            locator.options.remove(key);
            let error = backend
                .destroy_impl("vol-1", &locator, nfs_verified)
                .await
                .expect_err("a partial export identity must be refused");
            assert!(
                matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "nfs"),
                "missing {key} must be refused: {error:?}"
            );
        }
        assert!(file.exists(), "no refused destroy may unlink the file");
    }

    #[tokio::test]
    async fn nfs_destroy_refuses_a_relative_locator() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut locator = nfs_locator(&mount, &mount.join("vol-1.img"));
        locator.locator = "vol-1.img".to_string();

        let error = backend
            .destroy_impl("vol-1", &locator, nfs_verified)
            .await
            .expect_err("a relative nfs locator must never resolve under runtime_dir");
        assert_eq!(invalid_argument_field(error), "locator");
    }

    #[tokio::test]
    async fn nfs_destroy_refuses_an_unmounted_export_without_unlinking() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let file = mount.join("vol-1.img");
        std::fs::write(&file, b"tenant data").unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let locator = nfs_locator(&mount, &file);

        let error = backend
            .destroy_impl("vol-1", &locator, |_| Ok((0xef53, 0xab)))
            .await
            .expect_err("a non-NFS filesystem must not pass the fence");
        let (backend_name, reason) = backend_unavailable_reason(error);
        assert_eq!(backend_name, "nfs");
        assert!(
            reason.starts_with("NFS_EXPORT_UNMOUNTED:"),
            "unexpected reason: {reason}"
        );
        assert!(
            file.exists(),
            "the fence must run BEFORE the unlink; the file must survive"
        );
    }

    #[tokio::test]
    async fn nfs_destroy_refuses_an_identity_mismatch_without_unlinking() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let file = mount.join("vol-1.img");
        std::fs::write(&file, b"tenant data").unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let locator = nfs_locator(&mount, &file);

        let error = backend
            .destroy_impl("vol-1", &locator, |_| Ok((NFS_SUPER_MAGIC as i64, 0xbeef)))
            .await
            .expect_err("a different export fsid must not pass the fence");
        let (backend_name, reason) = backend_unavailable_reason(error);
        assert_eq!(backend_name, "nfs");
        assert!(
            reason.starts_with("NFS_EXPORT_IDENTITY_MISMATCH:"),
            "unexpected reason: {reason}"
        );
        assert!(
            file.exists(),
            "the fence must run BEFORE the unlink; the file must survive"
        );
    }

    #[tokio::test]
    async fn nfs_destroy_absent_file_on_a_verified_export_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let locator = nfs_locator(&mount, &mount.join("already-gone.img"));

        backend
            .destroy_impl("vol-1", &locator, nfs_verified)
            .await
            .expect("a genuinely absent file on a verified export is Ok");
    }

    #[tokio::test]
    async fn nfs_class_is_accepted_by_health() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let path = dir.path().join("vol.img");
        std::fs::File::create(&path).unwrap();
        let handle = format!("local-vol-1-{}", path.display());

        let health = backend.health("vol-1", &handle).await.unwrap();
        assert_eq!(health.status, "healthy");
    }

    #[tokio::test]
    async fn foreign_classes_are_refused_by_open() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        for class in ["iscsi", "lvm", "ceph", ""] {
            let locator = BackendLocator {
                backend_class: class.to_string(),
                locator: "vol.img".to_string(),
                options: Default::default(),
            };
            let result = backend
                .open("vol-1", &locator, &DevicePolicy::default())
                .await;
            let (backend_name, _) = backend_unavailable_reason(result.unwrap_err());
            assert_eq!(backend_name, class);
        }
    }

    #[test]
    fn nfs_locator_requires_mount_path_and_fsid() {
        let dir = tempfile::tempdir().unwrap();
        let base = nfs_locator(dir.path(), &dir.path().join("vol.img"));

        for key in ["nfs_mount_path", "nfs_fsid"] {
            let mut locator = base.clone();
            locator.options.remove(key);
            let field = invalid_argument_field(NfsLocatorSpec::parse(&locator).unwrap_err());
            assert_eq!(field, key, "missing {key} must name that option");

            let mut empty = base.clone();
            empty.options.insert(key.to_string(), String::new());
            let field = invalid_argument_field(NfsLocatorSpec::parse(&empty).unwrap_err());
            assert_eq!(field, key, "empty {key} must name that option");
        }
    }

    #[test]
    fn nfs_lease_directory_reuses_the_validated_locator_contract() {
        let dir = tempfile::tempdir().unwrap();
        let locator = nfs_locator(dir.path(), &dir.path().join("vol.img"));

        let location = nfs_lease_directory(&locator).unwrap();
        assert_eq!(location.mount_path, dir.path());
        assert_eq!(
            location.directory,
            location.mount_path.join(".chv").join("leases")
        );
        assert_eq!(location.fsid, NFS_TEST_FSID);

        // The same contract that gates open/destroy gates the witness: a
        // locator escaping the mount or missing the export identity is
        // refused before any witness path is derived.
        let mut missing_fsid = locator.clone();
        missing_fsid.options.remove("nfs_fsid");
        assert!(nfs_lease_directory(&missing_fsid).is_err());
        let escaping = nfs_locator(dir.path(), &dir.path().join("..").join("escape.img"));
        assert!(nfs_lease_directory(&escaping).is_err());
    }

    #[test]
    fn nfs_locator_rejects_malformed_fsid() {
        let dir = tempfile::tempdir().unwrap();
        for fsid in ["", "xyz", "0000000000000ab", "00000000000000ab00"] {
            let mut locator = nfs_locator(dir.path(), &dir.path().join("vol.img"));
            locator
                .options
                .insert("nfs_fsid".to_string(), fsid.to_string());
            assert_eq!(
                invalid_argument_field(NfsLocatorSpec::parse(&locator).unwrap_err()),
                "nfs_fsid"
            );
        }
    }

    #[test]
    fn nfs_locator_accepts_uppercase_fsid_but_canonicalizes_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut locator = nfs_locator(dir.path(), &dir.path().join("vol.img"));
        locator
            .options
            .insert("nfs_fsid".to_string(), "00000000000000AB".to_string());
        let spec = NfsLocatorSpec::parse(&locator).unwrap();
        assert_eq!(spec.expected_fsid, NFS_TEST_FSID);
    }

    #[test]
    fn nfs_relative_locator_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut locator = nfs_locator(dir.path(), &dir.path().join("vol.img"));
        locator.locator = "vol.img".to_string();

        assert_eq!(
            invalid_argument_field(NfsLocatorSpec::parse(&locator).unwrap_err()),
            "locator"
        );
    }

    #[test]
    fn nfs_locator_refuses_parent_directory_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let locator = nfs_locator(dir.path(), &dir.path().join("..").join("outside.img"));
        let error = NfsLocatorSpec::parse(&locator).unwrap_err();
        assert_eq!(invalid_argument_field(error), "locator");
    }

    #[test]
    fn nfs_locator_refuses_sibling_with_a_shared_string_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mnt/chv-shared");
        let evil = dir.path().join("mnt/chv-shared-evil");
        std::fs::create_dir_all(&mount).unwrap();
        std::fs::create_dir_all(&evil).unwrap();

        let locator = nfs_locator(&mount, &evil.join("vol.img"));
        let error = NfsLocatorSpec::parse(&locator).unwrap_err();
        assert_eq!(invalid_argument_field(error), "locator");
    }

    #[test]
    fn nfs_locator_refuses_symlink_escape_from_the_mount() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mount");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&mount).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, mount.join("link")).unwrap();

        let locator = nfs_locator(&mount, &mount.join("link/vol.img"));
        let error = NfsLocatorSpec::parse(&locator).unwrap_err();
        assert_eq!(invalid_argument_field(error), "locator");
    }

    #[test]
    fn nfs_raw_rule_matrix() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path();

        // (image_type, migratable, accepted)
        let cases: [(Option<&str>, Option<&str>, bool); 5] = [
            (Some("raw"), Some("true"), true),
            (Some("qcow2"), Some("true"), false),
            (Some("qcow2"), Some("false"), true),
            (Some("raw"), Some("false"), true),
            (None, None, true),
        ];

        for (image_type, migratable, accepted) in cases {
            let mut locator = nfs_locator(mount, &mount.join("vol.img"));
            locator.options.remove("image_type");
            locator.options.remove("migratable");
            if let Some(value) = image_type {
                locator
                    .options
                    .insert("image_type".to_string(), value.to_string());
            }
            if let Some(value) = migratable {
                locator
                    .options
                    .insert("migratable".to_string(), value.to_string());
            }

            let result = NfsLocatorSpec::parse(&locator);
            if accepted {
                let spec = result.unwrap_or_else(|error| {
                    panic!("({image_type:?}, {migratable:?}) must be accepted: {error:?}")
                });
                if image_type.is_none() {
                    assert_eq!(
                        spec.image_type,
                        DeclaredImageType::Raw,
                        "absent defaults to raw"
                    );
                }
                if migratable.is_none() {
                    assert!(!spec.migratable, "absent defaults to non-migratable");
                }
            } else {
                match result.unwrap_err() {
                    ChvError::InvalidArgument { field, reason } => {
                        assert_eq!(field, "image_type");
                        assert!(
                            reason.starts_with("NFS_WRONG_IMAGE_TYPE:"),
                            "unexpected reason: {reason}"
                        );
                    }
                    other => panic!("expected InvalidArgument, got {other:?}"),
                }
            }
        }
    }

    #[test]
    fn nfs_unknown_option_values_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let base = nfs_locator(dir.path(), &dir.path().join("vol.img"));

        for (key, value) in [("image_type", "vmdk"), ("migratable", "yes")] {
            let mut locator = base.clone();
            locator.options.insert(key.to_string(), value.to_string());
            let field = invalid_argument_field(NfsLocatorSpec::parse(&locator).unwrap_err());
            assert_eq!(field, key);
        }
    }

    #[test]
    fn nfs_export_source_is_accepted_but_not_used_for_a_decision() {
        let dir = tempfile::tempdir().unwrap();
        let mut locator = nfs_locator(dir.path(), &dir.path().join("vol.img"));
        locator.options.insert(
            "nfs_export_source".to_string(),
            "10.0.0.5:/export/chv".to_string(),
        );
        let without_source = nfs_locator(dir.path(), &dir.path().join("vol.img"));
        assert_eq!(
            NfsLocatorSpec::parse(&locator).unwrap(),
            NfsLocatorSpec::parse(&without_source).unwrap()
        );
    }

    #[test]
    fn fence_refuses_a_non_nfs_filesystem() {
        let dir = tempfile::tempdir().unwrap();
        let error =
            verify_nfs_export_with(dir.path(), NFS_TEST_FSID, |_| Ok((0xef53, 0xab))).unwrap_err();
        let (backend, reason) = backend_unavailable_reason(error);
        assert_eq!(backend, "nfs");
        assert!(
            reason.starts_with("NFS_EXPORT_UNMOUNTED:"),
            "unexpected reason: {reason}"
        );
    }

    #[test]
    fn fence_refuses_a_different_export_fsid() {
        let dir = tempfile::tempdir().unwrap();
        let error = verify_nfs_export_with(dir.path(), NFS_TEST_FSID, |_| Ok((0x6969, 0xbeef)))
            .unwrap_err();
        let (backend, reason) = backend_unavailable_reason(error);
        assert_eq!(backend, "nfs");
        assert!(
            reason.starts_with("NFS_EXPORT_IDENTITY_MISMATCH:"),
            "unexpected reason: {reason}"
        );
    }

    #[test]
    fn zero_fsid_is_accepted_but_only_fences_exact_equality() {
        let dir = tempfile::tempdir().unwrap();
        let zero = "0000000000000000";

        // The canonical 16-hex form admits all-zero (the lab kernel reports
        // zero fsid for NFSv4 mounts), so locator parsing does not refuse it.
        assert_eq!(canonical_nfs_fsid(zero).unwrap(), zero);

        // Zero matches zero: two different exports (or a rebuilt export) can
        // both report zero, so this proves only exact equality, not dataset
        // lineage. This is the disclosed zero-fsid limitation.
        verify_nfs_export_with(dir.path(), zero, |_| Ok((0x6969, 0)))
            .expect("zero fsid matches zero");

        // Any different observation is still refused as an identity mismatch.
        let error = verify_nfs_export_with(dir.path(), zero, |_| Ok((0x6969, 0xab))).unwrap_err();
        let (backend, reason) = backend_unavailable_reason(error);
        assert_eq!(backend, "nfs");
        assert!(
            reason.starts_with("NFS_EXPORT_IDENTITY_MISMATCH:"),
            "unexpected reason: {reason}"
        );
    }

    #[tokio::test]
    async fn provision_creates_exact_sized_raw_carrier_and_refuses_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut locator = artifact_locator("vol-prov.img");
        locator
            .options
            .insert("image_type".to_string(), "raw".to_string());
        locator
            .options
            .insert("migratable".to_string(), "true".to_string());
        assert!(backend.supports_provision("local"));
        assert!(backend.supports_provision("local-file"));
        assert!(backend.supports_provision("localdisk"));
        assert!(!backend.supports_provision("lvm"));
        assert!(!backend.supports_provision("nfs"));

        let export = backend
            .provision("vol-prov", &locator, 4096)
            .await
            .expect("provision local carrier");
        assert_eq!(export.export_kind, "raw");
        assert_eq!(
            export.export_path,
            dir.path().join("vol-prov.img").to_string_lossy()
        );
        let path = dir.path().join("vol-prov.img");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);
        assert_eq!(dir_entries(dir.path()), vec!["vol-prov.img".to_string()]);

        // A second provision for the same carrier must refuse and preserve the
        // existing bytes rather than truncating an unrelated artifact.
        std::fs::write(&path, b"provenance").unwrap();
        let error = backend
            .provision("vol-prov", &locator, 4096)
            .await
            .expect_err("existing carrier must refuse");
        assert!(matches!(error, ChvError::AlreadyExists { .. }), "{error:?}");
        assert_eq!(std::fs::read(&path).unwrap(), b"provenance");
    }

    #[test]
    fn provision_durability_syncs_file_then_parent_before_success() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol-sync-ok.img");
        let file_synced = std::cell::Cell::new(false);
        let parent_synced = std::cell::Cell::new(false);
        create_local_carrier_with(
            &path,
            4096,
            "local",
            |file| {
                assert!(!parent_synced.get(), "file sync must precede parent sync");
                assert_eq!(file.metadata().unwrap().len(), 4096);
                file_synced.set(true);
                Ok(())
            },
            |parent| {
                assert!(file_synced.get(), "parent sync must follow file sync");
                assert_eq!(parent, dir.path());
                parent_synced.set(true);
                Ok(())
            },
        )
        .expect("carrier creation with durability barriers");
        assert!(file_synced.get());
        assert!(parent_synced.get());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);
        assert_eq!(dir_entries(dir.path()), vec!["vol-sync-ok.img".to_string()]);
    }

    #[test]
    fn provision_file_sync_failure_removes_exact_sized_carrier() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol-file-sync-fail.img");
        let error = create_local_carrier_with(
            &path,
            4096,
            "local",
            |file| {
                assert_eq!(
                    file.metadata().unwrap().len(),
                    4096,
                    "the carrier is already exact-sized before the failed sync barrier"
                );
                Err(std::io::Error::other("injected file sync failure"))
            },
            |_| panic!("parent sync must not run after a failed file sync"),
        )
        .expect_err("file sync failure must fail provisioning");
        match error {
            ChvError::BackendUnavailable { backend, reason } => {
                assert_eq!(backend, "local");
                assert!(
                    reason.contains("failed to sync new volume file"),
                    "unexpected reason: {reason}"
                );
            }
            other => panic!("expected BackendUnavailable, got {other:?}"),
        }
        assert!(
            !path.exists(),
            "a failed file durability barrier must remove the exact-sized carrier"
        );
        assert!(
            dir_entries(dir.path()).is_empty(),
            "a failed provision must leave no artifact behind"
        );
    }

    #[test]
    fn provision_parent_sync_failure_removes_carrier() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol-parent-sync-fail.img");
        let error = create_local_carrier_with(
            &path,
            4096,
            "local",
            |file| file.sync_all(),
            |parent| {
                assert_eq!(parent, dir.path());
                assert!(
                    path.exists(),
                    "the carrier exists before the failed parent directory sync"
                );
                Err(std::io::Error::other("injected parent sync failure"))
            },
        )
        .expect_err("parent directory sync failure must fail provisioning");
        match error {
            ChvError::BackendUnavailable { backend, reason } => {
                assert_eq!(backend, "local");
                assert!(
                    reason.contains("failed to sync volume carrier directory"),
                    "unexpected reason: {reason}"
                );
            }
            other => panic!("expected BackendUnavailable, got {other:?}"),
        }
        assert!(
            !path.exists(),
            "a failed parent directory durability barrier must remove the carrier"
        );
        assert!(
            dir_entries(dir.path()).is_empty(),
            "a failed provision must leave no artifact behind"
        );
    }

    #[tokio::test]
    async fn provision_refuses_unqualified_classes_locators_options_and_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());

        let with_options = |class: &str, locator: &str, options: &[(&str, &str)]| {
            let mut loc = artifact_locator(locator);
            loc.backend_class = class.to_string();
            for (key, value) in options {
                loc.options.insert((*key).to_string(), (*value).to_string());
            }
            loc
        };
        let max_plus_one = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64 + 1;
        let cases: Vec<(&str, BackendLocator, u64)> = vec![
            (
                "foreign class",
                with_options("lvm", "vol-bad.img", &[]),
                4096,
            ),
            (
                "non-canonical locator",
                with_options("local", "other.img", &[]),
                4096,
            ),
            (
                "nfs option",
                with_options("local", "vol-bad.img", &[("nfs_mount_path", "/mnt/x")]),
                4096,
            ),
            (
                "unknown option",
                with_options("local", "vol-bad.img", &[("unexpected", "1")]),
                4096,
            ),
            (
                "qcow2 image",
                with_options("local", "vol-bad.img", &[("image_type", "qcow2")]),
                4096,
            ),
            (
                "invalid migratable",
                with_options("local", "vol-bad.img", &[("migratable", "maybe")]),
                4096,
            ),
            ("zero size", with_options("local", "vol-bad.img", &[]), 0),
            (
                "oversized",
                with_options("local", "vol-bad.img", &[]),
                max_plus_one,
            ),
        ];
        for (label, locator, size) in cases {
            let error = backend
                .provision("vol-bad", &locator, size)
                .await
                .expect_err(label);
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label} must be InvalidArgument, got {error:?}"
            );
        }
        assert!(
            dir_entries(dir.path()).is_empty(),
            "refused provisions must create nothing"
        );
    }

    fn artifact_locator(locator: &str) -> BackendLocator {
        BackendLocator {
            backend_class: "local".to_string(),
            locator: locator.to_string(),
            options: HashMap::new(),
        }
    }

    /// #990: an absent carrier is a successful observation, and the probe
    /// must not create anything on disk.
    #[tokio::test]
    async fn stat_artifact_reports_absent_without_creating() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let stat = backend
            .stat_artifact("vol-stat-absent", &artifact_locator("vol-stat-absent.img"))
            .await
            .unwrap();
        assert!(!stat.exists);
        assert!(!stat.part_in_flight);
        assert_eq!(stat.size_bytes, 0);
        assert!(
            dir_entries(dir.path()).is_empty(),
            "the read-only probe must not create the carrier"
        );
    }

    /// #990: a published carrier is reported with its size and is left
    /// byte-identical.
    #[tokio::test]
    async fn stat_artifact_reports_a_published_carrier() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol-stat-present.img");
        std::fs::write(&path, vec![7u8; 4096]).unwrap();
        let before = std::fs::read(&path).unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let stat = backend
            .stat_artifact(
                "vol-stat-present",
                &artifact_locator("vol-stat-present.img"),
            )
            .await
            .unwrap();
        assert!(stat.exists);
        assert!(!stat.part_in_flight);
        assert_eq!(stat.size_bytes, 4096);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// #990: a `.{dest}.{pid}.part` sibling is an in-flight publish. The probe
    /// reports it and never renames or deletes it.
    #[tokio::test]
    async fn stat_artifact_reports_an_in_flight_part_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join(".vol-stat-part.img.4321.part");
        std::fs::write(&part, vec![1u8; 16]).unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let stat = backend
            .stat_artifact("vol-stat-part", &artifact_locator("vol-stat-part.img"))
            .await
            .unwrap();
        assert!(!stat.exists);
        assert!(stat.part_in_flight);
        assert_eq!(stat.size_bytes, 0);
        assert!(part.exists(), "the probe must not delete a .part sibling");
    }

    /// Row 16: detached local locator resize grows a raw carrier in place on
    /// an exact old-size match, without creating a session.
    #[tokio::test]
    async fn local_backend_resize_at_locator_grows_raw_carrier_without_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol-loc.img");
        std::fs::write(&path, vec![0u8; 4096]).unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let mut locator = artifact_locator("vol-loc.img");
        locator
            .options
            .insert("image_type".to_string(), "raw".to_string());
        locator
            .options
            .insert("migratable".to_string(), "true".to_string());
        assert!(backend.supports_locator_resize("local"));
        assert!(backend.supports_locator_resize("local-file"));
        assert!(backend.supports_locator_resize("localdisk"));
        assert!(!backend.supports_locator_resize("lvm"));

        backend
            .resize_at_locator("vol-loc", &locator, 4096, 8192)
            .await
            .expect("raw carrier growth succeeds");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);
        assert!(dir_entries(dir.path()) == vec!["vol-loc.img".to_string()]);
    }

    /// Row 16: locator resize refuses wrong class/locator/options/format,
    /// invalid or non-growth sizes, stale old size, missing artifact, qcow2
    /// magic, and symlink following without mutating anything.
    #[tokio::test]
    async fn local_backend_resize_at_locator_refuses_unqualified_requests() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let path = dir.path().join("vol-bad.img");
        std::fs::write(&path, vec![0u8; 4096]).unwrap();
        let max_plus_one = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64 + 1;

        let base = || artifact_locator("vol-bad.img");
        let mut cases: Vec<(&str, BackendLocator, u64, u64, bool)> = Vec::new();
        let mut push = |label: &'static str,
                        mutate: fn(&mut BackendLocator),
                        old: u64,
                        new: u64,
                        expect_conflict: bool| {
            let mut locator = base();
            mutate(&mut locator);
            cases.push((label, locator, old, new, expect_conflict));
        };
        push(
            "non-local class",
            |l| l.backend_class = "lvm".into(),
            4096,
            8192,
            false,
        );
        push(
            "non-canonical locator",
            |l| l.locator = "other.img".into(),
            4096,
            8192,
            false,
        );
        push(
            "nfs option",
            |l| {
                l.options.insert("nfs_mount_path".into(), "/mnt/x".into());
            },
            4096,
            8192,
            false,
        );
        push(
            "unknown option",
            |l| {
                l.options.insert("unexpected".into(), "1".into());
            },
            4096,
            8192,
            false,
        );
        push(
            "declared qcow2",
            |l| {
                l.options.insert("image_type".into(), "qcow2".into());
            },
            4096,
            8192,
            false,
        );
        push(
            "invalid migratable",
            |l| {
                l.options.insert("migratable".into(), "maybe".into());
            },
            4096,
            8192,
            false,
        );
        push("zero old", |_| {}, 0, 8192, false);
        push("zero new", |_| {}, 4096, 0, false);
        push("equal", |_| {}, 4096, 4096, false);
        push("shrink", |_| {}, 4096, 2048, false);
        push(
            "oversized old",
            |_| {},
            max_plus_one,
            max_plus_one + 1,
            false,
        );
        push("oversized new", |_| {}, 4096, max_plus_one, false);
        push("stale old size", |_| {}, 2048, 8192, true);
        for (label, locator, old, new, expect_conflict) in cases {
            let error = backend
                .resize_at_locator("vol-bad", &locator, old, new)
                .await
                .expect_err(label);
            if expect_conflict {
                assert!(
                    matches!(error, ChvError::Conflict { .. }),
                    "{label} must be Conflict, got {error:?}"
                );
            } else {
                assert!(
                    matches!(error, ChvError::InvalidArgument { .. }),
                    "{label} must be InvalidArgument, got {error:?}"
                );
            }
            assert_eq!(
                std::fs::metadata(&path).unwrap().len(),
                4096,
                "{label} must not mutate the carrier"
            );
        }

        let missing = backend
            .resize_at_locator(
                "vol-missing",
                &artifact_locator("vol-missing.img"),
                4096,
                8192,
            )
            .await
            .expect_err("missing carrier");
        assert!(matches!(missing, ChvError::NotFound { .. }));

        let qcow_path = dir.path().join("vol-qcow.img");
        let mut qcow = vec![0u8; 4096];
        qcow[..4].copy_from_slice(b"QFI\xfb");
        std::fs::write(&qcow_path, qcow).unwrap();
        let error = backend
            .resize_at_locator("vol-qcow", &artifact_locator("vol-qcow.img"), 4096, 8192)
            .await
            .expect_err("qcow2 magic");
        assert!(matches!(error, ChvError::InvalidArgument { .. }));
        assert_eq!(std::fs::metadata(&qcow_path).unwrap().len(), 4096);

        let target = dir.path().join("target.img");
        std::fs::write(&target, vec![0u8; 4096]).unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("vol-link.img")).unwrap();
        let error = backend
            .resize_at_locator("vol-link", &artifact_locator("vol-link.img"), 4096, 8192)
            .await
            .expect_err("symlink carrier");
        assert!(matches!(error, ChvError::InvalidArgument { .. }));
        assert_eq!(std::fs::metadata(&target).unwrap().len(), 4096);
        let stat = backend
            .stat_artifact("vol-link", &artifact_locator("vol-link.img"))
            .await
            .unwrap();
        assert!(!stat.exists, "stat must not follow a symlink carrier");
    }

    /// #990: a non-local class is never interpreted as a local path by the
    /// local backend. `nfs` is included: its carrier lives on an export path
    /// that the control plane does not record on the target row, so a
    /// relative `{id}.img` probe would inspect the wrong filesystem and could
    /// report a false absence. The service refuses that class before probing.
    #[tokio::test]
    async fn stat_artifact_refuses_a_foreign_backend_class() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        assert!(backend.supports_artifact_stat("local"));
        assert!(backend.supports_artifact_stat("local-file"));
        assert!(backend.supports_artifact_stat("localdisk"));
        assert!(!backend.supports_artifact_stat("nfs"));
        assert!(!backend.supports_artifact_stat("lvm"));
        assert!(!backend.supports_artifact_stat("ceph"));
    }

    #[test]
    fn fence_accepts_matching_type_and_fsid() {
        verify_nfs_export_with(Path::new("/mnt/chv-shared"), NFS_TEST_FSID, |_| {
            Ok((0x6969, 0xab))
        })
        .unwrap();
    }

    #[test]
    fn fence_real_statfs_refuses_a_non_nfs_temp_dir() {
        let dir = tempfile::tempdir().unwrap();
        let error = verify_nfs_export_with(dir.path(), NFS_TEST_FSID, statfs_export).unwrap_err();
        let (backend, reason) = backend_unavailable_reason(error);
        assert_eq!(backend, "nfs");
        assert!(
            reason.starts_with("NFS_EXPORT_UNMOUNTED:"),
            "a tmpfs/ext4 temp dir must not pass: {reason}"
        );
    }

    #[test]
    #[ignore = "requires CHV_NFS_PROBE_TEST_PATH pointing at a real NFS mount"]
    fn fence_against_a_real_export_when_configured() {
        let path = match std::env::var("CHV_NFS_PROBE_TEST_PATH") {
            Ok(path) if !path.is_empty() => PathBuf::from(path),
            _ => {
                tracing::info!("CHV_NFS_PROBE_TEST_PATH unset; skipping real-export fence test");
                return;
            }
        };
        let (f_type, fsid) = statfs_export(&path).expect("statfs real export");
        tracing::info!(
            export = %path.display(),
            f_type = format_args!("0x{:x}", f_type as u32),
            fsid = format_args!("{fsid:016x}"),
            "real export identity"
        );
        verify_nfs_export_with(&path, &format!("{fsid:016x}"), statfs_export)
            .expect("real export must pass its own identity fence");
    }
    #[tokio::test]
    async fn local_backend_snapshot_identity_is_unique_and_fences_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("vol.img");
        std::fs::write(&source, b"same-size-snapshot-bytes").unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let handle = format!("local-vol-1-{}", source.display());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: Some("op-snapshot".to_string()),
            requester: None,
        };

        backend
            .prepare_snapshot("vol-1", &handle, ownership.clone(), "snap1")
            .await
            .unwrap();
        let first = backend
            .observe_snapshot("vol-1", &handle, "snap1")
            .await
            .unwrap();
        assert!(first.exists);
        let first_identity = first
            .identity
            .clone()
            .expect("prepared snapshot must carry a per-creation identity");
        assert!(first_identity.starts_with("v1:"));

        // Republish the same name with identical bytes: the per-creation token
        // must change even if inode/size/timestamp metadata collides.
        backend
            .prepare_snapshot("vol-1", &handle, ownership, "snap1")
            .await
            .unwrap();
        let second = backend
            .observe_snapshot("vol-1", &handle, "snap1")
            .await
            .unwrap();
        let second_identity = second
            .identity
            .expect("republished snapshot must carry a new identity");
        assert_ne!(
            first_identity, second_identity,
            "a same-name publication must not reuse the prior creation identity"
        );

        let stale_delete = backend
            .delete_snapshot_verified("vol-1", &handle, "snap1", &first_identity)
            .await;
        assert!(
            matches!(stale_delete, Err(ChvError::Conflict { .. })),
            "a stale identity must fail closed without deleting: {stale_delete:?}"
        );
        let snap = dir.path().join("vol-1-snap1.img");
        assert_eq!(
            std::fs::read(&snap).unwrap(),
            b"same-size-snapshot-bytes",
            "the replacement artifact must survive a stale-identity delete"
        );

        backend
            .delete_snapshot_verified("vol-1", &handle, "snap1", &second_identity)
            .await
            .expect("matching identity must delete the verified artifact");
        assert!(!snap.exists());
        let quarantine_dir = dir.path().join(SNAPSHOT_QUARANTINE_DIR);
        assert!(
            !quarantine_dir.exists() || std::fs::read_dir(&quarantine_dir).unwrap().count() == 0,
            "verified delete must not leave quarantine files behind"
        );
    }

    #[tokio::test]
    async fn local_backend_snapshot_without_identity_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let snap = dir.path().join("vol-1-snap1.img");
        std::fs::write(&snap, b"legacy-snapshot-without-token").unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let handle = "local-vol-1-vol.img";

        let observation = backend
            .observe_snapshot("vol-1", handle, "snap1")
            .await
            .unwrap();
        assert!(observation.exists);
        assert_eq!(
            observation.identity, None,
            "an artifact without a per-creation token cannot prove identity"
        );
        let refused = backend
            .delete_snapshot_verified("vol-1", handle, "snap1", "v1:whatever")
            .await;
        assert!(
            matches!(refused, Err(ChvError::Conflict { .. })),
            "verified delete must fail closed without a token: {refused:?}"
        );
        assert_eq!(
            std::fs::read(&snap).unwrap(),
            b"legacy-snapshot-without-token"
        );
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn local_backend_verified_delete_restores_a_replacement_raced_after_verify() {
        use std::sync::Barrier;

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("vol.img");
        std::fs::write(&source, b"original-snapshot-bytes").unwrap();
        let backend = Arc::new(LocalFileBackend::new(dir.path().to_path_buf()));
        let handle = format!("local-vol-1-{}", source.display());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: Some("op-snapshot".to_string()),
            requester: None,
        };
        backend
            .prepare_snapshot("vol-1", &handle, ownership, "snap1")
            .await
            .unwrap();
        let observed = backend
            .observe_snapshot("vol-1", &handle, "snap1")
            .await
            .unwrap();
        let original_identity = observed.identity.unwrap();
        let snap = dir.path().join("vol-1-snap1.img");

        let hook = Arc::new((Barrier::new(2), Barrier::new(2)));
        register_delete_verify_hook(&snap, Arc::clone(&hook));
        let backend_for_task = Arc::clone(&backend);
        let handle_for_task = handle.clone();
        let identity_for_task = original_identity.clone();
        let delete_task = tokio::spawn(async move {
            backend_for_task
                .delete_snapshot_verified("vol-1", &handle_for_task, "snap1", &identity_for_task)
                .await
        });

        let reached_hook = hook.clone();
        tokio::task::spawn_blocking(move || reached_hook.0.wait())
            .await
            .unwrap();
        // Publish a replacement at the canonical name after delete proved the
        // old artifact identity but before it quarantined the path.
        let replacement_tmp = dir.path().join(".replacement.tmp");
        let replacement_identity = write_token_snapshot(&replacement_tmp, b"newer-same-name-bytes");
        std::fs::rename(&replacement_tmp, &snap).unwrap();
        let release_hook = hook.clone();
        tokio::task::spawn_blocking(move || release_hook.1.wait())
            .await
            .unwrap();

        let result = delete_task.await.unwrap();
        unregister_delete_verify_hook(&snap);
        assert!(
            matches!(result, Err(ChvError::Conflict { .. })),
            "a replacement raced after verify must conflict: {result:?}"
        );
        assert_eq!(
            std::fs::read(&snap).unwrap(),
            b"newer-same-name-bytes",
            "the displaced replacement must be restored to the canonical name"
        );
        let after = backend
            .observe_snapshot("vol-1", &handle, "snap1")
            .await
            .unwrap();
        assert_eq!(
            after.identity.as_deref(),
            Some(replacement_identity.as_str())
        );
        let quarantine_dir = dir.path().join(SNAPSHOT_QUARANTINE_DIR);
        if quarantine_dir.exists() {
            assert_eq!(
                std::fs::read_dir(&quarantine_dir).unwrap().count(),
                0,
                "restored replacement must not leave quarantine residue"
            );
        }
    }

    #[tokio::test]
    async fn local_backend_verified_delete_restores_artifact_when_quarantine_unlink_fails() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("vol.img");
        std::fs::write(&source, b"snapshot-bytes-that-must-survive").unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let handle = format!("local-vol-1-{}", source.display());
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        backend
            .prepare_snapshot("vol-1", &handle, ownership, "snap1")
            .await
            .unwrap();
        let identity = backend
            .observe_snapshot("vol-1", &handle, "snap1")
            .await
            .unwrap()
            .identity
            .unwrap();
        let snap = dir.path().join("vol-1-snap1.img");

        register_delete_unlink_failure_hook(&snap);
        let result = backend
            .delete_snapshot_verified("vol-1", &handle, "snap1", &identity)
            .await;
        unregister_delete_unlink_failure_hook(&snap);
        assert!(
            matches!(result, Err(ChvError::BackendUnavailable { .. })),
            "an unlink failure must be reported, not hidden: {result:?}"
        );
        assert_eq!(
            std::fs::read(&snap).unwrap(),
            b"snapshot-bytes-that-must-survive",
            "the verified artifact must be restored when quarantine unlink fails"
        );
        let after = backend
            .observe_snapshot("vol-1", &handle, "snap1")
            .await
            .unwrap();
        assert_eq!(after.identity.as_deref(), Some(identity.as_str()));
        let quarantine_dir = dir.path().join(SNAPSHOT_QUARANTINE_DIR);
        assert!(
            !quarantine_dir.exists() || std::fs::read_dir(&quarantine_dir).unwrap().count() == 0,
            "a restored artifact must not remain in quarantine"
        );
    }

    #[tokio::test]
    async fn local_backend_quarantine_cleanup_sweeps_only_matching_identity() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalFileBackend::new(dir.path().to_path_buf());
        let handle = "local-vol-1-vol.img";
        let (quarantine_dir, _) = ensure_snapshot_quarantine_dir(dir.path()).unwrap();
        let matching = quarantine_dir.join("matching.tmp");
        let other = quarantine_dir.join("other.tmp");
        let expected_identity = write_token_snapshot(&matching, b"orphan-from-crashed-delete");
        let other_identity = write_token_snapshot(&other, b"unrelated-quarantine-entry");
        assert_ne!(expected_identity, other_identity);

        backend
            .cleanup_snapshot_quarantine("vol-1", handle, "snap1", &expected_identity)
            .await
            .unwrap();
        assert!(
            !matching.exists(),
            "the pending claim's quarantined orphan must be swept"
        );
        assert!(
            other.exists(),
            "quarantine entries with a different identity must be preserved"
        );
    }
}
