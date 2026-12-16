//! Operator-provided NFS mount validation (ADR-031 §1.1, E07.1a).
//!
//! This is an **environment probe**, not a storage backend. It answers the
//! control plane's preflight questions from the kernel's own view of the
//! mount: is the configured path actually an NFS mountpoint, which export is
//! behind it, is it mounted hard and at a supported version, is it writable,
//! and does it preserve sparse holes?
//!
//! Invariants:
//!
//! - never panics and never returns `Err`; a failure is [`NfsMountFacts`] with
//!   an `error_code` and a `detail`;
//! - never blocks the async runtime: the blocking core runs in
//!   `spawn_blocking` under a bounded [`tokio::time::timeout`];
//! - reports exactly what the kernel reports (source, fstype, super options)
//!   and never invents a mount path.
//!
//! The mount is operator-provided. CHV does not mount, unmount, or edit
//! `fstab`; it validates (ADR-031 §1.1).

use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use tracing::warn;

/// Apparent size of the sparse-probe file. Holes are what keep thin raw
/// volumes cheap on the export, so the probe must be large enough that a
/// materializing export is unmistakable.
const SPARSE_PROBE_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB

/// Block size reported by `st_blocks`.
const STAT_BLOCK_BYTES: u64 = 512;

/// Plain probe configuration, independent of `chv-config` so the probe can be
/// unit-tested and reused without the config crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NfsMountConfig {
    pub mount_path: PathBuf,
    pub probe_timeout_ms: u64,
    pub allow_v3_fallback: bool,
    pub require_sparse: bool,
}

/// Mount validation error codes (E07 epic §8). The probe returns these in
/// [`NfsMountFacts::error_code`] rather than as `Err`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NfsMountError {
    /// The configured path is not a mountpoint (or the export disappeared).
    Unmounted,
    /// The mountpoint exists but its `fstype` is neither `nfs` nor `nfs4`.
    WrongFstype,
    /// The mounted NFS version is below 4.1 and v3 fallback is not enabled.
    VersionUnsupported,
    /// The mount is `soft`, or omits the required `hard` option.
    SoftMount,
    /// The export is mounted read-only or is not writable by the service user.
    ReadOnly,
    /// The export materializes holes, so sparse raw volumes would consume
    /// their full apparent size.
    SparseUnsupported,
    /// The bounded probe budget elapsed before the mount responded.
    ProbeHung,
    /// The probe could not read mount identity or filesystem statistics.
    ProbeIo,
}

/// Validated facts about an operator-provided NFS mount. Every field is
/// best-effort: on failure the fields gathered before the error are kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NfsMountFacts {
    pub mount_path: String,
    /// Normalized `server:/export` from `/proc/self/mountinfo`.
    pub export_source: Option<String>,
    pub fstype: Option<String>,
    /// Mounted version, e.g. `"4.1"`.
    pub version: Option<String>,
    /// Super options from mountinfo (where `vers=`, `hard`/`soft`, `proto=`,
    /// `timeo=`, `retrans=`, and `addr=` live).
    pub options: Option<String>,
    /// `f_fsid` formatted as hex.
    pub fsid: Option<String>,
    pub writable: bool,
    pub sparse_capable: bool,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub capacity_bytes: u64,
    pub available_bytes: u64,
    pub validated_unix_ms: i64,
    pub error_code: Option<NfsMountError>,
    pub detail: Option<String>,
}

/// One `/proc/self/mountinfo` row, unescaped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountInfoEntry {
    pub mount_point: PathBuf,
    pub fstype: String,
    pub source: String,
    /// The field after the `-` separator.
    pub super_options: String,
}

/// Parse every row of `/proc/self/mountinfo`. Malformed rows are skipped;
/// this is a kernel interface but tolerant parsing keeps a probe from
/// panicking on an unfamiliar optional field.
pub fn parse_mountinfo(content: &str) -> Vec<MountInfoEntry> {
    content.lines().filter_map(parse_mountinfo_line).collect()
}

fn parse_mountinfo_line(line: &str) -> Option<MountInfoEntry> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    // id parent major:minor root mountpoint options [optional...] - fstype
    // source super_options
    let separator = fields.iter().position(|field| *field == "-")?;
    if separator < 5 || fields.len() < separator + 4 {
        return None;
    }
    Some(MountInfoEntry {
        mount_point: PathBuf::from(unescape_mountinfo(fields[4])),
        fstype: fields[separator + 1].to_string(),
        source: unescape_mountinfo(fields[separator + 2]),
        super_options: unescape_mountinfo(fields[separator + 3]),
    })
}

/// Find the mountinfo row whose mountpoint equals `mount_path`.
pub fn find_mountinfo_entry(content: &str, mount_path: &Path) -> Option<MountInfoEntry> {
    parse_mountinfo(content)
        .into_iter()
        .find(|entry| entry.mount_point == mount_path)
}

/// Decode the octal escapes mountinfo uses for space, tab, newline, and
/// backslash (`\040`, `\011`, `\012`, `\134`).
fn unescape_mountinfo(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() {
            let digits = &bytes[index + 1..index + 4];
            if digits.iter().all(|digit| (b'0'..=b'7').contains(digit)) {
                let value = (digits[0] - b'0') * 64 + (digits[1] - b'0') * 8 + (digits[2] - b'0');
                out.push(value);
                index += 4;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Normalize a mountinfo source to `server:/export`, trimming a trailing `/`
/// while preserving `server:/`. The kernel's value is never replaced with an
/// invented path.
pub fn normalize_export_source(source: &str) -> String {
    let trimmed = source.trim();
    if trimmed.ends_with(":/") {
        return trimmed.to_string();
    }
    trimmed.trim_end_matches('/').to_string()
}

/// Validate the identity/options of a resolved mount entry and return the
/// effective NFS version.
///
/// This is the pure half of the probe: error mapping is decided from the
/// mountinfo row alone, before any I/O. `fstype` must be `nfs`/`nfs4`; the
/// version must be at least 4.1 unless `allow_v3_fallback`; the mount must be
/// `hard` and must not be `soft` (a missing `hard` is not assumed).
pub fn validate_mount_identity(
    entry: &MountInfoEntry,
    allow_v3_fallback: bool,
) -> Result<String, NfsMountError> {
    if entry.fstype != "nfs" && entry.fstype != "nfs4" {
        return Err(NfsMountError::WrongFstype);
    }

    let version = option_value(&entry.super_options, "vers=")
        .map(str::to_string)
        .or_else(|| (entry.fstype == "nfs4").then(|| "4.1".to_string()));
    let Some(version) = version else {
        // A non-`nfs4` mount with no `vers=` cannot prove it is >= 4.1.
        return Err(NfsMountError::VersionUnsupported);
    };
    if !version_at_least_4_1(&version) && !allow_v3_fallback {
        return Err(NfsMountError::VersionUnsupported);
    }

    if has_option(&entry.super_options, "soft") {
        return Err(NfsMountError::SoftMount);
    }
    if !has_option(&entry.super_options, "hard") {
        return Err(NfsMountError::SoftMount);
    }

    Ok(version)
}

fn option_value<'a>(options: &'a str, key: &str) -> Option<&'a str> {
    options
        .split(',')
        .map(str::trim)
        .find_map(|token| token.strip_prefix(key))
        .filter(|value| !value.is_empty())
}

fn has_option(options: &str, name: &str) -> bool {
    options.split(',').any(|token| token.trim() == name)
}

fn version_at_least_4_1(version: &str) -> bool {
    let mut parts = version.split('.');
    let major = parts
        .next()
        .and_then(|part| part.parse::<u32>().ok())
        .unwrap_or(0);
    let minor = parts
        .next()
        .and_then(|part| part.parse::<u32>().ok())
        .unwrap_or(0);
    (major, minor) >= (4, 1)
}

/// Probe the configured mount with a bounded budget.
///
/// Never returns `Err`; see the module docs.
pub async fn probe_nfs_mount(cfg: &NfsMountConfig) -> NfsMountFacts {
    probe_nfs_mount_with(cfg.clone(), probe_nfs_mount_blocking).await
}

/// Timeout wrapper with an injectable blocking core, so the timeout path is
/// testable without a real hung mount.
///
/// The blocking task cannot be cancelled once started; the timeout only
/// bounds how long the caller waits for it (ADR-031 §1.1: a hung mount must
/// surface as unhealthy, never as a hung agent). Repeated callers such as the
/// inventory loop must use [`NfsProber`], which keeps exactly one such task
/// in flight; this one-shot wrapper is for a single probe.
pub async fn probe_nfs_mount_with<F>(cfg: NfsMountConfig, probe: F) -> NfsMountFacts
where
    F: FnOnce(&NfsMountConfig) -> NfsMountFacts + Send + 'static,
{
    let deadline_cfg = cfg.clone();
    let budget = Duration::from_millis(cfg.probe_timeout_ms);
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle.spawn_blocking(move || probe(&cfg)),
        Err(error) => {
            return failure(
                base_facts(&deadline_cfg),
                NfsMountError::ProbeIo,
                format!("could not spawn the blocking NFS probe: {error}"),
            );
        }
    };

    match tokio::time::timeout(budget, handle).await {
        Ok(Ok(facts)) => facts,
        Ok(Err(error)) => failure(
            base_facts(&deadline_cfg),
            NfsMountError::ProbeIo,
            format!("NFS probe task failed: {error}"),
        ),
        Err(_) => failure(
            base_facts(&deadline_cfg),
            NfsMountError::ProbeHung,
            format!(
                "NFS probe exceeded {} ms; the mount is unresponsive",
                deadline_cfg.probe_timeout_ms
            ),
        ),
    }
}

/// Single-flight NFS prober for repeated callers such as the inventory loop.
///
/// A hung `hard` mount leaves its `spawn_blocking` thread in uninterruptible
/// I/O long past the probe budget. Probing once per inventory cycle without a
/// guard therefore leaks one blocked thread per cycle until Tokio's blocking
/// pool (512 threads) is exhausted and every `spawn_blocking` task in the
/// agent starves. This prober serializes probes: the semaphore permit is
/// moved *into* the blocking closure, so it is released only when that thread
/// actually finishes — never when the caller's timeout expires. While a probe
/// is in flight, later calls synthesize `ProbeHung` facts immediately instead
/// of spawning another stuck thread.
pub struct NfsProber {
    slot: Arc<Semaphore>,
    /// Start timestamp (unix ms) of the in-flight blocking probe; 0 when
    /// none. Cleared by the closure's guard on normal return or unwind.
    inflight_start_unix_ms: Arc<AtomicI64>,
}

impl NfsProber {
    pub fn new() -> Self {
        Self {
            slot: Arc::new(Semaphore::new(1)),
            inflight_start_unix_ms: Arc::new(AtomicI64::new(0)),
        }
    }

    /// Probe with the single-flight guard. See [`NfsProber`].
    pub async fn probe(&self, cfg: &NfsMountConfig) -> NfsMountFacts {
        self.probe_with(cfg.clone(), probe_nfs_mount_blocking).await
    }

    /// Injectable-core variant of [`NfsProber::probe`] for tests.
    pub async fn probe_with<F>(&self, cfg: NfsMountConfig, probe: F) -> NfsMountFacts
    where
        F: FnOnce(&NfsMountConfig) -> NfsMountFacts + Send + 'static,
    {
        let permit = match self.slot.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                let started = self.inflight_start_unix_ms.load(Ordering::Acquire);
                let detail = if started > 0 {
                    format!(
                        "a previous NFS probe started at {started} is still in flight; \
                         the mount is unresponsive"
                    )
                } else {
                    "a previous NFS probe is still in flight; the mount is unresponsive".to_string()
                };
                return failure(base_facts(&cfg), NfsMountError::ProbeHung, detail);
            }
        };

        let started = now_unix_ms();
        self.inflight_start_unix_ms
            .store(started, Ordering::Release);
        let deadline_cfg = cfg.clone();
        let budget = Duration::from_millis(cfg.probe_timeout_ms);
        // The guard owns the permit and the start timestamp. It lives inside
        // the blocking closure, so dropping the caller's timeout future (or
        // its join handle) cannot release the slot.
        let inflight = InflightProbe {
            _slot: permit,
            started_unix_ms: Arc::clone(&self.inflight_start_unix_ms),
        };

        let handle = match tokio::runtime::Handle::try_current() {
            Ok(handle) => handle.spawn_blocking(move || {
                let _inflight = inflight;
                probe(&cfg)
            }),
            Err(error) => {
                drop(inflight);
                return failure(
                    base_facts(&deadline_cfg),
                    NfsMountError::ProbeIo,
                    format!("could not spawn the blocking NFS probe: {error}"),
                );
            }
        };

        match tokio::time::timeout(budget, handle).await {
            Ok(Ok(facts)) => facts,
            Ok(Err(error)) => failure(
                base_facts(&deadline_cfg),
                NfsMountError::ProbeIo,
                format!("NFS probe task failed: {error}"),
            ),
            Err(_) => failure(
                base_facts(&deadline_cfg),
                NfsMountError::ProbeHung,
                format!(
                    "NFS probe exceeded {} ms; the mount is unresponsive",
                    deadline_cfg.probe_timeout_ms
                ),
            ),
        }
    }
}

impl Default for NfsProber {
    fn default() -> Self {
        Self::new()
    }
}

/// Held for the lifetime of the blocking probe thread. Dropping it (normal
/// return or panic unwind) clears the in-flight timestamp and only then
/// releases the semaphore permit.
struct InflightProbe {
    _slot: OwnedSemaphorePermit,
    started_unix_ms: Arc<AtomicI64>,
}

impl Drop for InflightProbe {
    fn drop(&mut self) {
        self.started_unix_ms.store(0, Ordering::Release);
    }
}

/// Blocking probe core. Call through [`probe_nfs_mount`] so the async runtime
/// is never blocked; this function may perform network filesystem I/O.
pub fn probe_nfs_mount_blocking(cfg: &NfsMountConfig) -> NfsMountFacts {
    let mut facts = base_facts(cfg);

    let mountinfo = match fs::read_to_string("/proc/self/mountinfo") {
        Ok(content) => content,
        Err(error) => {
            return failure(
                facts,
                NfsMountError::ProbeIo,
                format!("could not read /proc/self/mountinfo: {error}"),
            );
        }
    };

    let Some(entry) = find_resolved_entry(&mountinfo, &cfg.mount_path) else {
        return failure(
            facts,
            NfsMountError::Unmounted,
            format!(
                "{} is not a mountpoint in /proc/self/mountinfo \
                 (a plain directory on the root filesystem is not an NFS mount)",
                cfg.mount_path.display()
            ),
        );
    };

    facts.fstype = Some(entry.fstype.clone());
    facts.export_source = Some(normalize_export_source(&entry.source));
    facts.options = Some(entry.super_options.clone());
    facts.version = option_value(&entry.super_options, "vers=")
        .map(str::to_string)
        .or_else(|| (entry.fstype == "nfs4").then(|| "4.1".to_string()));

    // Export identity and capacity come from the kernel. A failing statfs on
    // a matched entry means the export is gone or unreachable.
    match probe_space(&cfg.mount_path) {
        Ok(space) => {
            facts.fsid = Some(space.fsid);
            facts.capacity_bytes = space.capacity_bytes;
            facts.available_bytes = space.available_bytes;
        }
        Err(detail) => return failure(facts, NfsMountError::ProbeIo, detail),
    }

    match validate_mount_identity(&entry, cfg.allow_v3_fallback) {
        Ok(version) => facts.version = Some(version),
        Err(error) => {
            let detail = identity_error_detail(&entry, facts.version.as_deref(), error);
            return failure(facts, error, detail);
        }
    }

    match probe_writable(&cfg.mount_path) {
        Ok((uid, gid)) => {
            facts.writable = true;
            facts.uid = uid;
            facts.gid = gid;
        }
        Err(error) => {
            return failure(
                facts,
                NfsMountError::ReadOnly,
                format!(
                    "write probe in {} failed (must be mounted read-write and writable \
                     by the service user): {error}",
                    cfg.mount_path.display()
                ),
            );
        }
    }

    match probe_sparse(&cfg.mount_path) {
        Ok(probe) => {
            facts.sparse_capable = probe.sparse;
            if !probe.sparse && cfg.require_sparse {
                return failure(
                    facts,
                    NfsMountError::SparseUnsupported,
                    format!(
                        "export does not preserve holes: apparent {} bytes, allocated {} bytes \
                         after a {SPARSE_PROBE_BYTES}-byte sparse probe with two 4096-byte writes",
                        probe.apparent_bytes, probe.allocated_bytes
                    ),
                );
            }
        }
        Err(error) => {
            return failure(
                facts,
                NfsMountError::ProbeIo,
                format!("sparse probe failed: {error}"),
            );
        }
    }

    facts
}

fn find_resolved_entry(content: &str, configured: &Path) -> Option<MountInfoEntry> {
    // /proc/self/mountinfo reports canonical kernel paths; the operator's
    // configured path may traverse a symlink. Resolve where possible, then
    // fall back to the literal path for chroots/containers where
    // canonicalize fails.
    let resolved = fs::canonicalize(configured).unwrap_or_else(|_| configured.to_path_buf());
    find_mountinfo_entry(content, &resolved).or_else(|| find_mountinfo_entry(content, configured))
}

fn identity_error_detail(
    entry: &MountInfoEntry,
    version: Option<&str>,
    error: NfsMountError,
) -> String {
    match error {
        NfsMountError::WrongFstype => format!(
            "mountpoint fstype is {}; the nfs class requires nfs or nfs4",
            entry.fstype
        ),
        NfsMountError::VersionUnsupported => format!(
            "mounted NFS version {} is below 4.1 and allow_v3_fallback is false \
             (ADR-031 §1)",
            version.unwrap_or("unknown")
        ),
        NfsMountError::SoftMount => format!(
            "mount super options must contain hard and must not contain soft: {}",
            entry.super_options
        ),
        other => format!("mount identity rejected: {other:?}"),
    }
}

fn base_facts(cfg: &NfsMountConfig) -> NfsMountFacts {
    NfsMountFacts {
        mount_path: cfg.mount_path.to_string_lossy().into_owned(),
        validated_unix_ms: now_unix_ms(),
        ..NfsMountFacts::default()
    }
}

fn failure(
    mut facts: NfsMountFacts,
    error: NfsMountError,
    detail: impl Into<String>,
) -> NfsMountFacts {
    facts.error_code = Some(error);
    facts.detail = Some(detail.into());
    facts
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

struct SpaceFacts {
    fsid: String,
    capacity_bytes: u64,
    available_bytes: u64,
}

fn probe_space(path: &Path) -> Result<SpaceFacts, String> {
    let c_path = cstring_path(path)?;

    // SAFETY: `statfs` writes into the zeroed `statfs` value only on success;
    // the path is a valid NUL-terminated C string for the call's duration.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a valid NUL-terminated path and `stat` is a
    // writable `statfs` out-parameter; the kernel fills it only on success.
    if unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } != 0 {
        return Err(format!(
            "statfs {} failed: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    // `fsid_t` is `#[repr(C)] { __val: [c_int; 2] }` on Linux; read the two
    // words without depending on the private field name.
    // SAFETY: same size and alignment as the `[i32; 2]` Linux definition.
    let fsid_words: [i32; 2] = unsafe { std::mem::transmute(stat.f_fsid) };
    let fsid = format!("{:08x}{:08x}", fsid_words[0] as u32, fsid_words[1] as u32);

    // SAFETY: same contract as `statfs` above.
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a valid NUL-terminated path and `vfs` is a
    // writable `statvfs` out-parameter; the kernel fills it only on success.
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) } != 0 {
        return Err(format!(
            "statvfs {} failed: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    let fragment_size = if vfs.f_frsize != 0 {
        vfs.f_frsize
    } else {
        vfs.f_bsize
    } as u64;

    Ok(SpaceFacts {
        fsid,
        capacity_bytes: (vfs.f_blocks as u64).saturating_mul(fragment_size),
        available_bytes: (vfs.f_bavail as u64).saturating_mul(fragment_size),
    })
}

fn cstring_path(path: &Path) -> Result<CString, String> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("path contains an interior NUL: {}", path.display()))
}

fn probe_writable(dir: &Path) -> std::io::Result<(Option<u32>, Option<u32>)> {
    let guard = ProbeFileGuard::new(dir.join(format!(".chv-probe-write-{}", std::process::id())));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(guard.path())?;
    file.write_all(b"0")?;
    // The file's owner is the service user's effective UID/GID on the export
    // (after any squash). Report it; the control plane compares fleet-wide.
    let metadata = file.metadata()?;
    Ok((Some(metadata.uid()), Some(metadata.gid())))
}

struct SparseProbe {
    sparse: bool,
    apparent_bytes: u64,
    allocated_bytes: u64,
}

fn probe_sparse(dir: &Path) -> std::io::Result<SparseProbe> {
    let guard = ProbeFileGuard::new(dir.join(format!(".chv-probe-sparse-{}", std::process::id())));
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(guard.path())?;
    // `set_len` (ftruncate) establishes the apparent size and creates a hole;
    // never write zeros through the whole file.
    file.set_len(SPARSE_PROBE_BYTES)?;

    // NFS clients derive `st_blocks` from the server's allocation for a file
    // that was merely truncated, so a server that materializes holes only on
    // write would still look sparse. Touch the first and last block to force
    // the server's write-allocation path.
    let block = [0u8; 4096];
    file.write_at(&block, 0)?;
    file.write_at(&block, SPARSE_PROBE_BYTES - 4096)?;
    file.sync_data()?;
    drop(file);

    let metadata = fs::metadata(guard.path())?;
    let apparent_bytes = metadata.len();
    let allocated_bytes = metadata.blocks().saturating_mul(STAT_BLOCK_BYTES);
    if apparent_bytes == 0 {
        return Ok(SparseProbe {
            sparse: true,
            apparent_bytes,
            allocated_bytes,
        });
    }
    // Allocated must stay below 1% of apparent size (~8 KiB for 1 GiB).
    Ok(SparseProbe {
        sparse: allocated_bytes.saturating_mul(100) < apparent_bytes,
        apparent_bytes,
        allocated_bytes,
    })
}

/// Best-effort removal of a probe file. Cleanup failure is logged, not fatal:
/// the mount may already be gone, and a stale 1 GiB sparse file is harmless
/// on a compliant export.
struct ProbeFileGuard {
    path: PathBuf,
}

impl ProbeFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ProbeFileGuard {
    fn drop(&mut self) {
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => warn!(
                path = %self.path.display(),
                error = %error,
                "failed to remove NFS probe file; the export may be unreachable"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NFS41_MOUNTINFO: &str = "\
36 35 0:33 / /mnt/chv-shared rw,relatime shared:1 - nfs4 10.0.0.5:/export/chv \
rw,vers=4.1,rsize=1048576,wsize=1048576,hard,proto=tcp,timeo=600,retrans=2,sec=sys,addr=10.0.0.5
";

    const NFS3_MOUNTINFO: &str = "\
37 35 0:34 / /mnt/chv-shared rw,relatime shared:1 - nfs 10.0.0.5:/export/chv \
rw,vers=3,rsize=1048576,wsize=1048576,hard,proto=tcp,timeo=600,retrans=2,addr=10.0.0.5
";

    const EXT4_MOUNTINFO: &str = "\
38 35 8:1 / /mnt/chv-shared rw,relatime - ext4 /dev/sda1 rw,errors=continue
";

    const ESCAPED_MOUNTINFO: &str = "\
39 35 0:35 / /mnt/chv\\040shared rw,relatime shared:1 - nfs4 10.0.0.5:/export \
rw,vers=4.1,hard,timeo=600
";

    fn config(path: &str) -> NfsMountConfig {
        NfsMountConfig {
            mount_path: PathBuf::from(path),
            probe_timeout_ms: 2_000,
            allow_v3_fallback: false,
            require_sparse: true,
        }
    }

    fn entry(fstype: &str, options: &str) -> MountInfoEntry {
        MountInfoEntry {
            mount_point: PathBuf::from("/mnt/chv-shared"),
            fstype: fstype.to_string(),
            source: "10.0.0.5:/export/chv".to_string(),
            super_options: options.to_string(),
        }
    }

    #[test]
    fn parses_nfs4_mountinfo_and_super_options() {
        let entry = find_mountinfo_entry(NFS41_MOUNTINFO, Path::new("/mnt/chv-shared"))
            .expect("nfs4 row must resolve");
        assert_eq!(entry.mount_point, PathBuf::from("/mnt/chv-shared"));
        assert_eq!(entry.fstype, "nfs4");
        assert_eq!(entry.source, "10.0.0.5:/export/chv");
        assert!(entry.super_options.contains("vers=4.1"));
        assert!(entry.super_options.contains("hard"));
        assert!(entry.super_options.contains("timeo=600"));
        assert!(!entry.super_options.contains("relatime"));
        assert_eq!(
            validate_mount_identity(&entry, false),
            Ok("4.1".to_string())
        );
    }

    #[test]
    fn parses_nfs3_mountinfo() {
        let entry = find_mountinfo_entry(NFS3_MOUNTINFO, Path::new("/mnt/chv-shared"))
            .expect("nfs3 row must resolve");
        assert_eq!(entry.fstype, "nfs");
        assert!(entry.super_options.contains("vers=3"));
        assert_eq!(
            validate_mount_identity(&entry, false),
            Err(NfsMountError::VersionUnsupported)
        );
        assert_eq!(validate_mount_identity(&entry, true), Ok("3".to_string()));
    }

    #[test]
    fn parses_non_nfs_fstype() {
        let entry = find_mountinfo_entry(EXT4_MOUNTINFO, Path::new("/mnt/chv-shared"))
            .expect("ext4 row must resolve");
        assert_eq!(entry.fstype, "ext4");
        assert_eq!(
            validate_mount_identity(&entry, true),
            Err(NfsMountError::WrongFstype)
        );
    }

    #[test]
    fn parses_escaped_mount_path() {
        let entry = find_mountinfo_entry(ESCAPED_MOUNTINFO, Path::new("/mnt/chv shared"))
            .expect("escaped space must decode to a real space");
        assert_eq!(entry.mount_point, PathBuf::from("/mnt/chv shared"));
        assert_eq!(entry.fstype, "nfs4");
    }

    #[test]
    fn missing_mount_path_is_absent() {
        assert!(find_mountinfo_entry(NFS41_MOUNTINFO, Path::new("/mnt/other")).is_none());
    }

    #[test]
    fn normalizes_export_source_without_inventing_a_path() {
        assert_eq!(
            normalize_export_source("10.0.0.5:/export/chv/"),
            "10.0.0.5:/export/chv"
        );
        assert_eq!(normalize_export_source("10.0.0.5:/"), "10.0.0.5:/");
        assert_eq!(
            normalize_export_source("10.0.0.5:/export"),
            "10.0.0.5:/export"
        );
        assert_eq!(
            normalize_export_source("  server.example:/srv/nfs  "),
            "server.example:/srv/nfs"
        );
    }

    #[test]
    fn nfs4_without_vers_defaults_to_4_1() {
        let entry = entry("nfs4", "rw,hard,proto=tcp,timeo=600,retrans=2");
        assert_eq!(
            validate_mount_identity(&entry, false),
            Ok("4.1".to_string())
        );
    }

    #[test]
    fn rejects_soft_mount() {
        let entry = entry("nfs4", "rw,vers=4.1,soft,proto=tcp,timeo=600");
        assert_eq!(
            validate_mount_identity(&entry, false),
            Err(NfsMountError::SoftMount)
        );
    }

    #[test]
    fn rejects_missing_hard_option() {
        let entry = entry("nfs4", "rw,vers=4.1,proto=tcp,timeo=600,retrans=2");
        assert_eq!(
            validate_mount_identity(&entry, false),
            Err(NfsMountError::SoftMount)
        );
    }

    #[test]
    fn rejects_version_below_4_1_without_fallback() {
        let entry = entry("nfs", "rw,vers=4.0,hard,proto=tcp,timeo=600");
        assert_eq!(
            validate_mount_identity(&entry, false),
            Err(NfsMountError::VersionUnsupported)
        );
    }

    #[test]
    fn accepts_version_below_4_1_with_fallback() {
        let entry = entry("nfs", "rw,vers=3,hard,proto=tcp,timeo=600");
        assert_eq!(validate_mount_identity(&entry, true), Ok("3".to_string()));
    }

    #[test]
    fn rejects_nfs_without_a_version() {
        let entry = entry("nfs", "rw,hard,proto=tcp,timeo=600");
        assert_eq!(
            validate_mount_identity(&entry, true),
            Err(NfsMountError::VersionUnsupported)
        );
    }

    #[test]
    fn sparse_probe_writes_extent_ends_and_preserves_holes() {
        let dir = tempfile::tempdir().expect("tempdir");

        let probe = probe_sparse(dir.path()).expect("sparse probe on a local temp dir");

        assert_eq!(probe.apparent_bytes, SPARSE_PROBE_BYTES);
        assert!(
            probe.allocated_bytes.saturating_mul(100) < probe.apparent_bytes,
            "allocated {} bytes of {} apparent bytes",
            probe.allocated_bytes,
            probe.apparent_bytes
        );
        assert!(
            probe.sparse,
            "local filesystems (tmpfs/ext4) must preserve holes: allocated {} of {} bytes",
            probe.allocated_bytes, probe.apparent_bytes
        );
        // The RAII guard removes the probe file on success too.
        assert_eq!(
            fs::read_dir(dir.path()).expect("read temp dir").count(),
            0,
            "probe file must be removed"
        );
    }

    #[tokio::test]
    async fn timeout_wrapper_returns_probe_hung_from_a_slow_probe() {
        let mut cfg = config("/mnt/chv-shared");
        cfg.probe_timeout_ms = 25;

        let facts = probe_nfs_mount_with(cfg, |_cfg| {
            std::thread::sleep(Duration::from_millis(300));
            NfsMountFacts::default()
        })
        .await;

        assert_eq!(facts.error_code, Some(NfsMountError::ProbeHung));
        assert_eq!(facts.mount_path, "/mnt/chv-shared");
        assert!(
            facts
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("25 ms")),
            "detail should name the budget: {:?}",
            facts.detail
        );
    }

    fn nfs_storage_config(path: &str) -> chv_config::NfsStorageConfig {
        chv_config::NfsStorageConfig {
            enabled: true,
            mount_path: Some(PathBuf::from(path)),
            probe_timeout_ms: 10,
            allow_v3_fallback: false,
            require_sparse: true,
        }
    }

    #[tokio::test]
    async fn inflight_probe_is_skipped_without_spawning_again() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::mpsc;

        let prober = NfsProber::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut cfg = config("/mnt/chv-shared");
        cfg.probe_timeout_ms = 10;

        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let first_calls = Arc::clone(&calls);
        let first = prober
            .probe_with(cfg.clone(), move |probe_cfg| {
                first_calls.fetch_add(1, Ordering::SeqCst);
                let _ = started_tx.send(());
                std::thread::sleep(Duration::from_millis(200));
                let _ = done_tx.send(());
                base_facts(probe_cfg)
            })
            .await;
        assert_eq!(first.error_code, Some(NfsMountError::ProbeHung));
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the first probe must start");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let second_calls = Arc::clone(&calls);
        let second = prober
            .probe_with(cfg.clone(), move |probe_cfg| {
                second_calls.fetch_add(1, Ordering::SeqCst);
                base_facts(probe_cfg)
            })
            .await;
        assert_eq!(second.error_code, Some(NfsMountError::ProbeHung));
        assert!(
            second
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("still in flight")),
            "skip detail must name the in-flight probe: {:?}",
            second.detail
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "an in-flight skip must not spawn a second probe"
        );

        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the first probe must finish");
        // The done signal is sent just before the closure returns; wait for
        // the guard to drop its permit before probing again.
        for _ in 0..200 {
            if prober.slot.available_permits() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let third_calls = Arc::clone(&calls);
        let third = prober
            .probe_with(cfg, move |probe_cfg| {
                third_calls.fetch_add(1, Ordering::SeqCst);
                base_facts(probe_cfg)
            })
            .await;
        assert!(third.error_code.is_none(), "slot must be free again");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn successful_probe_releases_the_single_flight_slot() {
        use std::sync::atomic::AtomicUsize;

        let prober = NfsProber::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let cfg = config("/mnt/chv-shared");

        for _ in 0..2 {
            let probe_calls = Arc::clone(&calls);
            let facts = prober
                .probe_with(cfg.clone(), move |probe_cfg| {
                    probe_calls.fetch_add(1, Ordering::SeqCst);
                    base_facts(probe_cfg)
                })
                .await;
            assert!(facts.error_code.is_none());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn inflight_skip_facts_never_advertise() {
        use std::sync::mpsc;

        let prober = NfsProber::new();
        let mut cfg = config("/mnt/chv-shared");
        cfg.probe_timeout_ms = 5;
        let (started_tx, started_rx) = mpsc::channel();
        let first = prober
            .probe_with(cfg.clone(), move |_probe_cfg| {
                let _ = started_tx.send(());
                std::thread::sleep(Duration::from_millis(200));
                NfsMountFacts::default()
            })
            .await;
        assert_eq!(first.error_code, Some(NfsMountError::ProbeHung));
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the first probe must start");

        let before = now_unix_ms();
        let skip = prober.probe_with(cfg, base_facts).await;
        let after = now_unix_ms();

        assert_eq!(skip.mount_path, "/mnt/chv-shared");
        assert_eq!(skip.error_code, Some(NfsMountError::ProbeHung));
        assert!(
            skip.validated_unix_ms >= before && skip.validated_unix_ms <= after,
            "synthesized timestamp must be now: {} not in [{before}, {after}]",
            skip.validated_unix_ms
        );

        let report = crate::nfs_advertisement::nfs_inventory_report(
            &nfs_storage_config("/mnt/chv-shared"),
            "local",
            skip,
        )
        .expect("enabled config reports facts");
        assert!(!report.advertise_class);
    }

    #[tokio::test]
    async fn unmounted_temp_dir_reports_unmounted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = config(&dir.path().to_string_lossy());
        cfg.probe_timeout_ms = 5_000;

        let facts = probe_nfs_mount(&cfg).await;

        assert_eq!(facts.error_code, Some(NfsMountError::Unmounted));
        assert!(facts.detail.is_some());
        assert!(facts.validated_unix_ms > 0);
    }

    #[tokio::test]
    #[ignore = "requires CHV_NFS_PROBE_TEST_PATH pointing at a real NFSv4.1 mount"]
    async fn probe_real_nfs_mount_when_configured() {
        let path = match std::env::var("CHV_NFS_PROBE_TEST_PATH") {
            Ok(path) if !path.is_empty() => path,
            _ => {
                tracing::info!("CHV_NFS_PROBE_TEST_PATH unset; skipping real-mount probe");
                return;
            }
        };
        let cfg = NfsMountConfig {
            mount_path: PathBuf::from(&path),
            probe_timeout_ms: 10_000,
            allow_v3_fallback: false,
            require_sparse: true,
        };

        let facts = probe_nfs_mount(&cfg).await;
        assert!(
            facts.error_code.is_none(),
            "real NFS probe at {path} failed: {facts:?}"
        );
        assert!(facts.writable, "export is not writable: {facts:?}");
        assert!(
            facts.sparse_capable,
            "export does not preserve holes: {facts:?}"
        );
        if let Ok(expected) = std::env::var("CHV_NFS_PROBE_EXPECT_SOURCE") {
            if !expected.is_empty() {
                assert_eq!(facts.export_source.as_deref(), Some(expected.as_str()));
            }
        }

        // Re-run the allocation probe directly so the observed numbers are
        // visible in the test log, not only asserted inside the full probe.
        let probe = probe_sparse(Path::new(&path)).expect("sparse probe on the real export");
        assert!(
            probe.sparse,
            "export does not preserve holes: apparent {} bytes, allocated {} bytes",
            probe.apparent_bytes, probe.allocated_bytes
        );
        assert!(
            probe.allocated_bytes.saturating_mul(100) < probe.apparent_bytes,
            "allocated {} bytes must stay below 1% of {} apparent bytes",
            probe.allocated_bytes,
            probe.apparent_bytes
        );
        tracing::info!(
            apparent_bytes = probe.apparent_bytes,
            allocated_bytes = probe.allocated_bytes,
            "sparse probe on the real export"
        );
        tracing::info!(?facts, "NFS probe facts");
    }
}
