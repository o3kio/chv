//! E08: stord's half of the offline `local` → `nfs` volume copy.
//!
//! The normative procedure is `docs/specs/cluster/nfs-shared-storage-spec.md`
//! §5.7; the byte loop runs in stord because `LocalFileBackend` serves both
//! classes in one process (D-E08-1). The control plane orchestrates, journals,
//! compares the two digests, and then calls [`commit_copy`] (the
//! `CommitVolumeCopy` RPC) to rename the verified temp into its final `nfs`
//! path. `CopyVolume` itself never renames: it stops at a durable,
//! digest-verified temp file and reports `COMPLETED`. The CP cannot perform the
//! rename because it has no datapath and must not mount the export (ADR-004).
//!
//! # Trust and authority
//!
//! * The CP `volume_lease` row is the arbiter; the export witness is a fence
//!   (D-CL1). `CopyVolume` carries the CP's `dest_lease` grant through for
//!   audit parity with `OpenVolume.lease`, but this module deliberately does
//!   not adjudicate lease epochs itself. The copy session is what makes a
//!   racing attach/`OpenVolume` fail closed while the temp is live (D-E08-6).
//! * Both digests are **node-attested**: stord computes them, the CP records
//!   and compares them. That is the existing live-migration posture, not CP
//!   byte verification (which needs attestation and is an E13 follow-up).
//! * A mismatch quarantines the temp: it is never renamed and the source
//!   stays authoritative. Equal size is not evidence — both files are sized
//!   to the source length before any byte is copied.
//!
//! # Durability
//!
//! The copy loop is buffered on purpose (no `O_DIRECT`: nothing boots during
//! the copy, D-E08-4). After the last chunk, stord fsyncs the temp file and
//! its parent directory **before** computing the destination digest, so the
//! digest cannot come from page cache and a power loss cannot truncate an
//! apparently "verified" volume. `write_block` is untouched: an fsync per
//! 4 MiB migration block would be catastrophic.
//!
//! # Cancellation and restart
//!
//! Cancellation is cooperative: a flag is checked between chunks. The temp is
//! left in place for the control-plane reaper, and a copy cancelled before
//! completion reports `ROLLED_BACK`. Registry state (like the migration task
//! table) is in-memory; a stord restart loses the task and the CP reaper
//! reclaims the orphan temp.

use crate::migration::volume_digest::{compute_volume_digest, VolumeDigest};
use crate::session::{Session, SessionTable};
use chv_common::types::{BackendLocator, DevicePolicy};
use chv_errors::ChvError;
use chv_stord_api::chv_stord_api as proto;
use chv_stord_backends::local::nfs_volume_path;
use chv_stord_backends::{StorageBackend, DIRTY_TRACKING_BLOCK_SIZE};
use dashmap::DashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{info, warn};

/// Contract codes kept verbatim in the status payload (the epic's error table).
pub const UNSUPPORTED_CODE: &str = "VOLUME_MIGRATION_UNSUPPORTED";
pub const IN_PROGRESS_CODE: &str = "VOLUME_MIGRATION_IN_PROGRESS";
pub const CHECKSUM_MISMATCH_CODE: &str = "VOLUME_MIGRATION_CHECKSUM_MISMATCH";
pub const NOT_READY_CODE: &str = "VOLUME_MIGRATION_NOT_READY";

/// Default copy chunk when `CopyOptions.chunk_bytes` is 0.
pub const DEFAULT_COPY_CHUNK_BYTES: u64 = DIRTY_TRACKING_BLOCK_SIZE;

/// Upper bound on a caller-requested chunk. The proto documents that the
/// value is clamped; this keeps a hostile/buggy caller from asking stord to
/// allocate an unbounded read buffer.
pub const MAX_COPY_CHUNK_BYTES: u64 = 64 * 1024 * 1024;

/// Stord-side phase of an offline copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeCopyPhase {
    /// Validation, source open, and temp creation.
    Precheck,
    /// Chunks are being copied into the temp.
    Copying,
    /// Copy is durable; both full-range digests are being computed.
    Verifying,
    /// Reserved. Commit is a synchronous `CommitVolumeCopy` call whose result
    /// is the outcome, so a copy never reports this phase: a poller that saw
    /// `Completed` must not later observe a copy moving back to `Committing`.
    Committing,
    /// Both digests matched; the temp is ready for `CommitVolumeCopy`.
    Completed,
    /// The copy failed; the temp is left quarantined (never renamed).
    Failed,
    /// Cancelled before completion; the temp is left for the CP/reaper.
    RolledBack,
}

impl VolumeCopyPhase {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::RolledBack)
    }

    pub fn to_proto(self) -> proto::VolumeCopyPhase {
        match self {
            Self::Precheck => proto::VolumeCopyPhase::Precheck,
            Self::Copying => proto::VolumeCopyPhase::Copying,
            Self::Verifying => proto::VolumeCopyPhase::Verifying,
            Self::Committing => proto::VolumeCopyPhase::Committing,
            Self::Completed => proto::VolumeCopyPhase::Completed,
            Self::Failed => proto::VolumeCopyPhase::Failed,
            Self::RolledBack => proto::VolumeCopyPhase::RolledBack,
        }
    }
}

/// Progress and integrity evidence shared by `CopyVolumeResponse` and
/// `GetVolumeCopyStatusResponse`.
#[derive(Debug, Clone)]
pub struct VolumeCopyState {
    pub phase: VolumeCopyPhase,
    pub bytes_copied: u64,
    pub total_bytes: u64,
    pub source_digest: Option<VolumeDigest>,
    pub dest_digest: Option<VolumeDigest>,
    pub error_code: String,
    pub error_message: String,
}

impl Default for VolumeCopyState {
    fn default() -> Self {
        Self {
            phase: VolumeCopyPhase::Precheck,
            bytes_copied: 0,
            total_bytes: 0,
            source_digest: None,
            dest_digest: None,
            error_code: String::new(),
            error_message: String::new(),
        }
    }
}

/// One live or recently finished copy, keyed by `copy_id` in
/// [`VolumeCopyTable`].
#[derive(Debug)]
pub struct VolumeCopyTask {
    pub volume_id: String,
    pub copy_id: String,
    /// Temp path under the export (`{mount}/{volume_id}.migr-{op8}.img`).
    pub temp_path: PathBuf,
    /// Source handle stord opened read-only; also the copy session's handle.
    /// Empty between admission and a successful source open, then immutable.
    pub source_handle: RwLock<String>,
    pub state: RwLock<VolumeCopyState>,
    /// Absolute final path once `CommitVolumeCopy` renamed the temp. A replay
    /// returns this; the temp no longer exists.
    committed_path: RwLock<Option<PathBuf>>,
    cancel: AtomicBool,
}

impl VolumeCopyTask {
    pub fn new(
        volume_id: String,
        copy_id: String,
        temp_path: PathBuf,
        source_handle: String,
        total_bytes: u64,
    ) -> Self {
        Self {
            volume_id,
            copy_id,
            temp_path,
            source_handle: RwLock::new(source_handle),
            state: RwLock::new(VolumeCopyState {
                total_bytes,
                ..VolumeCopyState::default()
            }),
            committed_path: RwLock::new(None),
            cancel: AtomicBool::new(false),
        }
    }

    pub async fn source_handle(&self) -> String {
        self.source_handle.read().await.clone()
    }

    /// Cooperative cancel: the copy loop observes this at the next chunk
    /// boundary.
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn is_cancel_requested(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub async fn is_terminal(&self) -> bool {
        self.state.read().await.phase.is_terminal()
    }

    pub async fn committed_path(&self) -> Option<PathBuf> {
        self.committed_path.read().await.clone()
    }

    /// Terminal check that never waits. Used by admission while iterating the
    /// registry: a task whose state lock is contended is conservatively
    /// treated as live, which can only refuse an extra copy, never admit two.
    fn is_terminal_now(&self) -> bool {
        match self.state.try_read() {
            Ok(state) => state.phase.is_terminal(),
            Err(_) => false,
        }
    }

    async fn set_phase(&self, phase: VolumeCopyPhase) {
        self.state.write().await.phase = phase;
    }

    async fn set_progress(&self, bytes_copied: u64) {
        self.state.write().await.bytes_copied = bytes_copied;
    }

    async fn store_digests(&self, source: VolumeDigest, dest: VolumeDigest) {
        let mut state = self.state.write().await;
        state.source_digest = Some(source);
        state.dest_digest = Some(dest);
    }

    async fn fail(&self, error_code: impl Into<String>, message: impl Into<String>) {
        let mut state = self.state.write().await;
        state.phase = VolumeCopyPhase::Failed;
        state.error_code = error_code.into();
        state.error_message = message.into();
    }
}

/// In-memory registry of volume copies, shaped like [`crate::migration::task::MigrationTaskTable`].
///
/// Admission is serialized so two copy attempts for the same volume cannot
/// both pass the "is one live?" check. Terminal tasks stay in the table so a
/// replay of the same `copy_id` returns its recorded status (idempotency).
#[derive(Debug, Clone, Default)]
pub struct VolumeCopyTable {
    inner: Arc<DashMap<String, Arc<VolumeCopyTask>>>,
    admission: Arc<tokio::sync::Mutex<()>>,
}

impl VolumeCopyTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, copy_id: &str) -> Option<Arc<VolumeCopyTask>> {
        self.inner.get(copy_id).map(|entry| entry.clone())
    }

    pub fn remove(&self, copy_id: &str) -> Option<Arc<VolumeCopyTask>> {
        self.inner.remove(copy_id).map(|(_, task)| task)
    }

    /// A live (non-terminal) copy for `volume_id`, used to refuse a second
    /// writer and to fail a racing `OpenVolume` closed.
    pub fn find_live_for_volume(&self, volume_id: &str) -> Option<Arc<VolumeCopyTask>> {
        self.inner
            .iter()
            .find(|entry| entry.value().volume_id == volume_id && !entry.value().is_terminal_now())
            .map(|entry| entry.value().clone())
    }

    /// Admit `task`, enforcing the idempotency contract:
    ///
    /// * the same `copy_id` returns the existing task (never a second loop);
    /// * a different live `copy_id` for the same `volume_id` is refused as
    ///   busy (`VOLUME_MIGRATION_IN_PROGRESS`).
    pub async fn admit(&self, task: Arc<VolumeCopyTask>) -> Result<Arc<VolumeCopyTask>, ChvError> {
        let _guard = self.admission.lock().await;
        if let Some(existing) = self.get(&task.copy_id) {
            return Ok(existing);
        }
        if let Some(live) = self.find_live_for_volume(&task.volume_id) {
            return Err(busy_error(&task.volume_id, &live.copy_id));
        }
        self.inner.insert(task.copy_id.clone(), task.clone());
        Ok(task)
    }
}

fn unsupported_error(reason: impl Into<String>) -> ChvError {
    ChvError::Unimplemented {
        reason: format!("{UNSUPPORTED_CODE}: {}", reason.into()),
    }
}

fn busy_error(volume_id: &str, copy_id: &str) -> ChvError {
    ChvError::Conflict {
        resource: format!("{IN_PROGRESS_CODE}: volume copy already live"),
        id: format!("{volume_id} (copy_id {copy_id})"),
    }
}

/// Render a status for the wire. Content-free by construction: digests are
/// hashes and the error messages never carry volume bytes.
pub async fn status_proto(task: &VolumeCopyTask) -> proto::VolumeCopyStatus {
    let state = task.state.read().await;
    proto::VolumeCopyStatus {
        phase: state.phase.to_proto() as i32,
        bytes_copied: state.bytes_copied,
        total_bytes: state.total_bytes,
        source_digest: state
            .source_digest
            .as_ref()
            .map(VolumeDigest::display)
            .unwrap_or_default(),
        dest_digest: state
            .dest_digest
            .as_ref()
            .map(VolumeDigest::display)
            .unwrap_or_default(),
        error_code: state.error_code.clone(),
        error_message: state.error_message.clone(),
    }
}

/// A validated copy request, after the API boundary's allowlist checks.
#[derive(Debug)]
pub(crate) struct CopyRequest {
    pub volume_id: String,
    pub copy_id: String,
    pub source: BackendLocator,
    pub dest: BackendLocator,
    /// Carried for audit parity with `OpenVolume.lease`; see the module docs
    /// on why stord does not adjudicate the grant here.
    pub dest_lease: Option<proto::VolumeLeaseGrant>,
    pub options: proto::CopyOptions,
}

/// Start an offline copy and return its initial status.
///
/// The expensive work (source open, temp creation) happens before the
/// background loop starts so the caller gets typed refusals synchronously:
/// an existing temp is `ALREADY_EXISTS` (the agent must "resume by polling"
/// the same `copy_id`), a bad locator is `INVALID_ARGUMENT`, and a qcow2 or
/// foreign class is `UNIMPLEMENTED`.
pub(crate) async fn start_copy<B: StorageBackend>(
    backend: Arc<B>,
    sessions: Arc<SessionTable>,
    copies: Arc<VolumeCopyTable>,
    runtime_dir: &Path,
    request: CopyRequest,
) -> Result<proto::CopyVolumeResponse, ChvError> {
    let volume_id = request.volume_id;
    let copy_id = request.copy_id;

    if !chv_common::is_safe_id(&volume_id) {
        return Err(ChvError::InvalidArgument {
            field: "volume_id".to_string(),
            reason: format!("'{volume_id}' is not a safe id (must be a single path component)"),
        });
    }
    if !chv_common::is_safe_id(&copy_id) {
        return Err(ChvError::InvalidArgument {
            field: "copy_id".to_string(),
            reason: format!("'{copy_id}' is not a safe id (must be a single path component)"),
        });
    }

    // Idempotency first: a replay of the same copy_id must return the recorded
    // status even if the temp/status has moved on since the first call.
    if let Some(existing) = copies.get(&copy_id) {
        if existing.volume_id != volume_id {
            return Err(ChvError::InvalidArgument {
                field: "copy_id".to_string(),
                reason: format!(
                    "copy_id '{copy_id}' already belongs to volume '{}', not '{volume_id}'",
                    existing.volume_id
                ),
            });
        }
        return Ok(copy_response(&existing).await);
    }

    validate_classes(&request.source, &request.dest)?;
    let chunk_bytes = validate_options(&request.options)?;

    let temp_path = nfs_volume_path(&request.dest)?;
    let final_name = format!("{volume_id}.img");
    if temp_path.file_name().and_then(|name| name.to_str()) == Some(final_name.as_str()) {
        return Err(ChvError::InvalidArgument {
            field: "dest.locator".to_string(),
            reason: format!(
                "dest.locator is the FINAL path '{}'; CopyVolume writes a temp path and the \
                 control plane performs the rename",
                temp_path.display()
            ),
        });
    }

    let source_path = resolve_source_path(runtime_dir, &request.source);
    match tokio::fs::metadata(&source_path).await {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => {
            return Err(ChvError::InvalidArgument {
                field: "source.locator".to_string(),
                reason: format!(
                    "source '{}' is not a regular file; the offline copy supports raw files only",
                    source_path.display()
                ),
            });
        }
        Err(error) => {
            return Err(ChvError::NotFound {
                resource: "source volume".to_string(),
                id: format!("{} ({error})", source_path.display()),
            });
        }
    }
    let canonical_source = tokio::fs::canonicalize(&source_path)
        .await
        .unwrap_or_else(|_| source_path.clone());
    if canonical_source == temp_path {
        return Err(ChvError::InvalidArgument {
            field: "dest.locator".to_string(),
            reason: "source and destination resolve to the same file".to_string(),
        });
    }

    // Reserve the volume before doing any work, so a second copy_id cannot
    // race this one through the pre-open window.
    let task = Arc::new(VolumeCopyTask::new(
        volume_id.clone(),
        copy_id.clone(),
        temp_path.clone(),
        String::new(),
        0,
    ));
    let task = match copies.admit(task).await {
        Ok(task) => task,
        Err(error) => return Err(error),
    };

    // From here every error must release the reservation and the temporary
    // resources acquired for this attempt.
    let source = match backend
        .open(
            &volume_id,
            &request.source,
            &DevicePolicy {
                read_only: true,
                ..DevicePolicy::default()
            },
        )
        .await
    {
        Ok(export) => export,
        Err(error) => {
            copies.remove(&copy_id);
            return Err(error);
        }
    };

    let size_bytes = match backend
        .volume_size(&volume_id, &source.attachment_handle)
        .await
    {
        Ok(size) => size,
        Err(error) => {
            copies.remove(&copy_id);
            let _ = backend.close(&volume_id, &source.attachment_handle).await;
            return Err(error);
        }
    };

    if let Err(error) =
        ensure_raw_source(&*backend, &volume_id, &source.attachment_handle, size_bytes).await
    {
        copies.remove(&copy_id);
        let _ = backend.close(&volume_id, &source.attachment_handle).await;
        return Err(error);
    }

    // O_EXCL semantics: never truncate an existing temp. `AlreadyExists` is
    // the resume signal, not a new copy (the CP/agent polls the same
    // copy_id). ENOSPC maps to the contract's capacity code.
    if let Err(error) = create_temp(&temp_path, size_bytes).await {
        copies.remove(&copy_id);
        let _ = backend.close(&volume_id, &source.attachment_handle).await;
        return Err(error);
    }

    {
        let mut state = task.state.write().await;
        state.total_bytes = size_bytes;
        state.phase = VolumeCopyPhase::Copying;
    }
    *task.source_handle.write().await = source.attachment_handle.clone();

    // The copy session is the fence: a racing OpenVolume fails closed (see
    // `open_volume`), and destroy refuses while any session exists. It stays
    // live after COMPLETED until the CP closes it post-commit (D-E08-6); a
    // failed/cancelled copy releases it so the source is usable again.
    sessions.upsert(Session {
        volume_id: volume_id.clone(),
        vm_id: None,
        attachment_handle: source.attachment_handle.clone(),
        export_kind: "volume-copy".to_string(),
        export_path: source.export_path.clone(),
        runtime_status: "copying".to_string(),
    });

    info!(
        volume_id = %volume_id,
        copy_id = %copy_id,
        temp = %temp_path.display(),
        total_bytes = size_bytes,
        dest_lease_present = request.dest_lease.is_some(),
        "starting offline local→nfs volume copy"
    );

    let job = CopyJob {
        volume_id: volume_id.clone(),
        source_handle: source.attachment_handle.clone(),
        dest_handle: handle_for_path(&volume_id, &temp_path),
        temp_path: temp_path.clone(),
        size_bytes,
        chunk_bytes,
    };
    tokio::spawn(run_copy(backend, sessions, task.clone(), job));

    Ok(copy_response(&task).await)
}

async fn copy_response(task: &VolumeCopyTask) -> proto::CopyVolumeResponse {
    proto::CopyVolumeResponse {
        result: Some(proto::Result {
            status: chv_errors::ErrorCode::OK.to_string(),
            error_code: chv_errors::ErrorCode::OK.to_string(),
            human_summary: String::new(),
        }),
        copy_id: task.copy_id.clone(),
        volume_id: task.volume_id.clone(),
        attachment_handle: task.source_handle().await,
        status: Some(status_proto(task).await),
    }
}

fn validate_classes(source: &BackendLocator, dest: &BackendLocator) -> Result<(), ChvError> {
    if !matches!(
        source.backend_class.as_str(),
        "local" | "local-file" | "localdisk"
    ) {
        return Err(unsupported_error(format!(
            "source class '{}' is not a local class (local | local-file | localdisk)",
            source.backend_class
        )));
    }
    if dest.backend_class != "nfs" {
        return Err(unsupported_error(format!(
            "destination class '{}' is not nfs",
            dest.backend_class
        )));
    }
    if let Some(image_type) = source.options.get("image_type") {
        if image_type.trim() == "qcow2" {
            return Err(unsupported_error(
                "qcow2 sources are not supported; the offline copy is raw only",
            ));
        }
    }
    if let Some(image_type) = dest.options.get("image_type") {
        if image_type.trim() == "qcow2" {
            return Err(unsupported_error(
                "qcow2 destinations are not supported; the offline copy is raw only",
            ));
        }
    }
    Ok(())
}

fn validate_options(options: &proto::CopyOptions) -> Result<u64, ChvError> {
    let algorithm = options.digest_algo.trim();
    if !algorithm.is_empty() && algorithm != "sha256" {
        return Err(unsupported_error(format!(
            "unsupported digest_algo '{algorithm}' (this stord supports sha256)"
        )));
    }
    let chunk = match options.chunk_bytes {
        0 => DEFAULT_COPY_CHUNK_BYTES,
        requested => requested.min(MAX_COPY_CHUNK_BYTES),
    };
    Ok(chunk)
}

fn resolve_source_path(runtime_dir: &Path, source: &BackendLocator) -> PathBuf {
    let path = Path::new(&source.locator);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        runtime_dir.join(path)
    }
}

/// The handle shape the local backend mints for an absolute locator:
/// `local-{volume_id}-{path}`. The copy engine uses it to read/sync the temp
/// through the backend's existing primitives (`sync_volume`,
/// `compute_volume_digest`) instead of inventing a second file-format layer.
fn handle_for_path(volume_id: &str, path: &Path) -> String {
    format!("local-{}-{}", volume_id, path.display())
}

async fn ensure_raw_source<B: StorageBackend>(
    backend: &B,
    volume_id: &str,
    handle: &str,
    size_bytes: u64,
) -> Result<(), ChvError> {
    if size_bytes < 4 {
        return Ok(());
    }
    let head = backend
        .read_block(volume_id, handle, 0, 4)
        .await
        .map_err(|error| ChvError::Io {
            path: format!("source volume {volume_id}"),
            source: std::io::Error::other(format!("could not read source header: {error}")),
        })?;
    if head == b"QFI\xfb" {
        return Err(unsupported_error(
            "source image is qcow2; the offline copy is raw only (no conversion)",
        ));
    }
    Ok(())
}

/// The contract's capacity code is preserved for an ENOSPC that lands mid-run
/// (the CP budgeted `capacity_bytes`, but another writer can still consume the
/// export's headroom between preflight and the copy). Everything else is a
/// plain `Io` naming the path.
fn copy_io_error(path: &Path, error: std::io::Error) -> ChvError {
    if error.raw_os_error() == Some(libc::ENOSPC) {
        return ChvError::ResourceExhausted {
            reason: format!(
                "NFS_CAPACITY_EXHAUSTED: copy to '{}' ran out of space: {error}",
                path.display()
            ),
        };
    }
    ChvError::Io {
        path: path.display().to_string(),
        source: error,
    }
}

async fn create_temp(path: &Path, size_bytes: u64) -> Result<(), ChvError> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let file = match std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // Not an error to retry blindly: it means this temp is already
                // the destination of a prior copy. The caller must poll the
                // existing copy_id rather than start a second copy.
                return Err(ChvError::AlreadyExists {
                    resource: "volume copy temp".to_string(),
                    id: path.display().to_string(),
                });
            }
            Err(error) if error.raw_os_error() == Some(libc::ENOSPC) => {
                return Err(ChvError::ResourceExhausted {
                    reason: format!(
                        "NFS_CAPACITY_EXHAUSTED: failed to create copy temp '{}': {error}",
                        path.display()
                    ),
                });
            }
            Err(error) => return Err(copy_io_error(&path, error)),
        };
        file.set_len(size_bytes)
            .map_err(|error| copy_io_error(&path, error))?;
        // The temp exists and is sized before the loop starts; a crash here
        // leaves a reclaimable orphan rather than a half-named final volume.
        Ok(())
    })
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!("copy temp creation task panicked: {error}"),
    })?
}

struct CopyJob {
    volume_id: String,
    source_handle: String,
    dest_handle: String,
    temp_path: PathBuf,
    size_bytes: u64,
    chunk_bytes: u64,
}

enum CopyOutcome {
    Completed,
}

enum CopyError {
    Cancelled,
    DigestMismatch { source: String, dest: String },
    Other(ChvError),
}

impl From<ChvError> for CopyError {
    fn from(error: ChvError) -> Self {
        Self::Other(error)
    }
}

async fn run_copy<B: StorageBackend>(
    backend: Arc<B>,
    sessions: Arc<SessionTable>,
    task: Arc<VolumeCopyTask>,
    job: CopyJob,
) {
    let volume_id = job.volume_id.clone();
    let copy_id = task.copy_id.clone();

    match copy_loop(&*backend, &task, &job).await {
        Ok(CopyOutcome::Completed) => {
            task.set_phase(VolumeCopyPhase::Completed).await;
            info!(
                volume_id = %volume_id,
                copy_id = %copy_id,
                temp = %job.temp_path.display(),
                "offline volume copy verified; temp left in place for the CP commit"
            );
        }
        Err(CopyError::Cancelled) => {
            task.set_phase(VolumeCopyPhase::RolledBack).await;
            sessions.remove(&volume_id, &job.source_handle);
            info!(
                volume_id = %volume_id,
                copy_id = %copy_id,
                temp = %job.temp_path.display(),
                "offline volume copy cancelled cooperatively; temp left for the reaper"
            );
        }
        Err(CopyError::DigestMismatch { source, dest }) => {
            task.fail(
                CHECKSUM_MISMATCH_CODE,
                format!(
                    "{CHECKSUM_MISMATCH_CODE}: source {source} does not match destination {dest}; \
                     temp quarantined"
                ),
            )
            .await;
            sessions.remove(&volume_id, &job.source_handle);
            warn!(
                volume_id = %volume_id,
                copy_id = %copy_id,
                temp = %job.temp_path.display(),
                "offline volume copy digest mismatch; temp quarantined (never renamed)"
            );
        }
        Err(CopyError::Other(error)) => {
            let code = error.error_code();
            task.fail(code, error.to_string()).await;
            sessions.remove(&volume_id, &job.source_handle);
            warn!(
                volume_id = %volume_id,
                copy_id = %copy_id,
                temp = %job.temp_path.display(),
                error = %error,
                "offline volume copy failed; temp quarantined (never renamed)"
            );
        }
    }
}

async fn copy_loop<B: StorageBackend>(
    backend: &B,
    task: &VolumeCopyTask,
    job: &CopyJob,
) -> Result<CopyOutcome, CopyError> {
    use tokio::io::{AsyncSeekExt, AsyncWriteExt};

    if task.is_cancel_requested() {
        return Err(CopyError::Cancelled);
    }

    let mut file = match tokio::fs::OpenOptions::new()
        .write(true)
        .open(&job.temp_path)
        .await
    {
        Ok(file) => file,
        Err(error) => {
            return Err(CopyError::Other(ChvError::Io {
                path: job.temp_path.display().to_string(),
                source: error,
            }))
        }
    };

    let mut offset: u64 = 0;
    while offset < job.size_bytes {
        // Cooperative cancellation: checked between chunks, before the read,
        // so a cancel never waits for a whole volume to finish.
        if task.is_cancel_requested() {
            return Err(CopyError::Cancelled);
        }
        let length = job.chunk_bytes.min(job.size_bytes - offset);
        let data = backend
            .read_block(&job.volume_id, &job.source_handle, offset, length)
            .await
            .map_err(CopyError::Other)?;
        if data.len() != length as usize {
            return Err(CopyError::Other(ChvError::Internal {
                reason: format!(
                    "short read at offset {offset}: expected {length} bytes, got {}",
                    data.len()
                ),
            }));
        }
        file.seek(std::io::SeekFrom::Start(offset))
            .await
            .map_err(|error| CopyError::Other(copy_io_error(&job.temp_path, error)))?;
        file.write_all(&data)
            .await
            .map_err(|error| CopyError::Other(copy_io_error(&job.temp_path, error)))?;
        offset += length;
        task.set_progress(offset).await;
    }

    // Durability order (D-E08-4): copy → fsync file → fsync parent dir →
    // digest. The backend primitive is called once; it is deliberately not
    // folded into `write_block`.
    file.sync_all().await.map_err(|error| {
        CopyError::Other(ChvError::Io {
            path: job.temp_path.display().to_string(),
            source: error,
        })
    })?;
    drop(file);
    backend
        .sync_volume(&job.volume_id, &job.dest_handle)
        .await
        .map_err(CopyError::Other)?;

    task.set_phase(VolumeCopyPhase::Verifying).await;

    // The single digest implementation: `compute_volume_digest` streams the
    // full logical range through `read_block` on both sides. A second
    // implementation is exactly the failure this epic exists to prevent.
    let source_digest =
        compute_volume_digest(backend, &job.volume_id, &job.source_handle, job.size_bytes)
            .await
            .map_err(|error| {
                CopyError::Other(ChvError::Internal {
                    reason: format!("source digest failed: {error}"),
                })
            })?;
    let dest_digest =
        compute_volume_digest(backend, &job.volume_id, &job.dest_handle, job.size_bytes)
            .await
            .map_err(|error| {
                CopyError::Other(ChvError::Internal {
                    reason: format!("destination digest failed: {error}"),
                })
            })?;

    task.store_digests(source_digest.clone(), dest_digest.clone())
        .await;

    if source_digest != dest_digest {
        return Err(CopyError::DigestMismatch {
            source: source_digest.display(),
            dest: dest_digest.display(),
        });
    }

    Ok(CopyOutcome::Completed)
}

/// D-E08-9: rename the verified temp into its final `nfs` path.
///
/// The control plane calls this only after both digests match, so this is the
/// commit's datapath half: stord owns the export and the CP never mounts it
/// (ADR-004). The temp must be `COMPLETED`, the final locator must sit in the
/// same directory with the volume's conventional name, and an unrelated file
/// already at the final path is refused rather than overwritten. A replay
/// returns the recorded path, so the agent can retry a lost response.
pub(crate) async fn commit_copy<B: StorageBackend>(
    backend: &B,
    copies: &VolumeCopyTable,
    copy_id: &str,
    final_locator: &BackendLocator,
) -> Result<PathBuf, ChvError> {
    let Some(task) = copies.get(copy_id) else {
        return Err(ChvError::NotFound {
            resource: "volume copy".to_string(),
            id: copy_id.to_string(),
        });
    };
    let final_path = nfs_volume_path(final_locator)?;

    if let Some(committed) = task.committed_path().await {
        if committed != final_path {
            return Err(ChvError::InvalidArgument {
                field: "final_dest.locator".to_string(),
                reason: format!(
                    "copy '{copy_id}' already committed to '{}', not '{}'",
                    committed.display(),
                    final_path.display()
                ),
            });
        }
        return Ok(committed);
    }

    if !task.is_terminal().await {
        return Err(ChvError::Conflict {
            resource: format!("{}: volume copy is not verified yet", NOT_READY_CODE),
            id: copy_id.to_string(),
        });
    }
    let phase = task.state.read().await.phase;
    if phase != VolumeCopyPhase::Completed {
        return Err(ChvError::Conflict {
            resource: format!(
                "{}: volume copy '{copy_id}' is {phase:?}, not verified",
                NOT_READY_CODE
            ),
            id: copy_id.to_string(),
        });
    }

    let expected_name = format!("{}.img", task.volume_id);
    if final_path.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str()) {
        return Err(ChvError::InvalidArgument {
            field: "final_dest.locator".to_string(),
            reason: format!(
                "final path '{}' must be named '{expected_name}'",
                final_path.display()
            ),
        });
    }
    if final_path.parent() != task.temp_path.parent() {
        return Err(ChvError::InvalidArgument {
            field: "final_dest.locator".to_string(),
            reason: format!(
                "final path '{}' must be in the temp's directory '{}'",
                final_path.display(),
                task.temp_path.parent().unwrap_or(Path::new("")).display()
            ),
        });
    }

    // Rename overwrites on POSIX, so an existing unrelated final path must be
    // refused explicitly. The committed-path replay above already returned, so
    // anything here is not this copy's own output.
    match tokio::fs::metadata(&final_path).await {
        Ok(_) => {
            return Err(ChvError::AlreadyExists {
                resource: "volume copy destination".to_string(),
                id: final_path.display().to_string(),
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(ChvError::Io {
                path: final_path.display().to_string(),
                source: error,
            })
        }
    }

    let temp_path = task.temp_path.clone();
    let rename_to = final_path.clone();
    tokio::task::spawn_blocking(move || std::fs::rename(&temp_path, &rename_to))
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!("commit rename task panicked: {error}"),
        })?
        .map_err(|error| ChvError::Io {
            path: final_path.display().to_string(),
            source: error,
        })?;

    // The rename is only durable once the directory entry is fsynced; reuse
    // the backend primitive so there is exactly one durability path.
    let final_handle = handle_for_path(&task.volume_id, &final_path);
    backend.sync_volume(&task.volume_id, &final_handle).await?;

    *task.committed_path.write().await = Some(final_path.clone());
    info!(
        copy_id = %copy_id,
        volume_id = %task.volume_id,
        final_path = %final_path.display(),
        "offline volume copy committed; temp renamed into place"
    );
    Ok(final_path)
}

/// Cooperative cancel for a running copy. A missing `copy_id` is
/// `NOT_FOUND`; cancelling a terminal copy is a benign no-op so a cancel
/// racing completion does not manufacture an error.
pub(crate) async fn cancel_copy(copies: &VolumeCopyTable, copy_id: &str) -> Result<(), ChvError> {
    let Some(task) = copies.get(copy_id) else {
        return Err(ChvError::NotFound {
            resource: "volume copy".to_string(),
            id: copy_id.to_string(),
        });
    };
    if task.is_terminal().await {
        return Ok(());
    }
    task.request_cancel();
    info!(
        copy_id,
        "requested cooperative cancellation of offline volume copy"
    );
    Ok(())
}

/// Read a copy's CP-visible status, or `None` for an unknown `copy_id`.
pub(crate) async fn get_status(
    copies: &VolumeCopyTable,
    copy_id: &str,
) -> Option<proto::VolumeCopyStatus> {
    match copies.get(copy_id) {
        Some(task) => Some(status_proto(&task).await),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::StorageServiceImpl;
    use chv_observability::Metrics;
    use chv_stord_api::chv_stord_api::storage_service_server::StorageService;
    use chv_stord_backends::LocalFileBackend;
    use std::time::Duration;
    use tonic::Request;

    const NFS_TEST_FSID: &str = "00000000000000ab";

    fn service(root: &Path) -> StorageServiceImpl<LocalFileBackend> {
        StorageServiceImpl::new(
            Arc::new(LocalFileBackend::new(root.to_path_buf())),
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            root.to_path_buf(),
            vec!["local".to_string(), "nfs".to_string()],
            vec![],
            vec![],
            vec![],
            None,
        )
    }

    fn nfs_locator(mount: &Path, temp: &Path) -> proto::BackendLocator {
        proto::BackendLocator {
            backend_class: "nfs".to_string(),
            locator: temp.to_string_lossy().into_owned(),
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

    fn common_nfs_locator(mount: &Path, locator: &Path) -> BackendLocator {
        BackendLocator {
            backend_class: "nfs".to_string(),
            locator: locator.to_string_lossy().into_owned(),
            options: [
                (
                    "nfs_mount_path".to_string(),
                    mount.to_string_lossy().into_owned(),
                ),
                ("nfs_fsid".to_string(), NFS_TEST_FSID.to_string()),
            ]
            .into_iter()
            .collect(),
        }
    }

    fn copy_request(
        volume_id: &str,
        copy_id: &str,
        source: &Path,
        mount: &Path,
        temp: &Path,
        chunk_bytes: u64,
    ) -> proto::CopyVolumeRequest {
        proto::CopyVolumeRequest {
            meta: Some(proto::Meta {
                operation_id: "op-copy".to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            copy_id: copy_id.to_string(),
            source: Some(proto::BackendLocator {
                backend_class: "local".to_string(),
                locator: source.to_string_lossy().into_owned(),
                options: Default::default(),
            }),
            dest: Some(nfs_locator(mount, temp)),
            dest_lease: Some(proto::VolumeLeaseGrant {
                lease_epoch: 2,
                lease_holder_node_id: "node-a".to_string(),
                lease_operation_id: "op-copy".to_string(),
                lease_expires_unix_ms: 0,
            }),
            options: Some(proto::CopyOptions {
                digest_algo: "sha256".to_string(),
                fsync: true,
                chunk_bytes,
            }),
        }
    }

    async fn call_copy(
        svc: &StorageServiceImpl<LocalFileBackend>,
        request: proto::CopyVolumeRequest,
    ) -> proto::CopyVolumeResponse {
        StorageService::copy_volume(svc, Request::new(request))
            .await
            .unwrap()
            .into_inner()
    }

    async fn status(
        svc: &StorageServiceImpl<LocalFileBackend>,
        copy_id: &str,
    ) -> proto::GetVolumeCopyStatusResponse {
        StorageService::get_volume_copy_status(
            svc,
            Request::new(proto::GetVolumeCopyStatusRequest {
                copy_id: copy_id.to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner()
    }

    async fn wait_terminal(
        svc: &StorageServiceImpl<LocalFileBackend>,
        copy_id: &str,
    ) -> proto::VolumeCopyStatus {
        for _ in 0..2000 {
            let response = status(svc, copy_id).await;
            let status = response.status.expect("status must be present");
            let phase = proto::VolumeCopyPhase::try_from(status.phase).unwrap();
            if matches!(
                phase,
                proto::VolumeCopyPhase::Completed
                    | proto::VolumeCopyPhase::Failed
                    | proto::VolumeCopyPhase::RolledBack
            ) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("copy {copy_id} did not reach a terminal phase");
    }

    fn pattern(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_add(seed)).collect()
    }

    fn mangled(mut bytes: Vec<u8>) -> Vec<u8> {
        // Same length, different content: the zero-fill/equal-size trap.
        if let Some(first) = bytes.first_mut() {
            *first ^= 0xFF;
        }
        bytes
    }

    fn handle_for(volume_id: &str, path: &Path) -> String {
        format!("local-{}-{}", volume_id, path.display())
    }

    async fn digest_of(path: &Path, volume_id: &str, backend: &LocalFileBackend) -> VolumeDigest {
        let size = std::fs::metadata(path).unwrap().len();
        compute_volume_digest(backend, volume_id, &handle_for(volume_id, path), size)
            .await
            .expect("digest over an existing file")
    }

    #[tokio::test]
    async fn happy_path_copies_raw_and_reports_equal_digests() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let source = root.path().join("source.img");
        let original = pattern(8 * 1024, 7);
        std::fs::write(&source, &original).unwrap();
        let temp = mount.join("vol-1.migr-abcd1234.img");

        let svc = service(root.path());
        let response = call_copy(
            &svc,
            copy_request("vol-1", "copy-1", &source, &mount, &temp, 1024),
        )
        .await;
        assert_eq!(response.copy_id, "copy-1");
        assert_eq!(response.volume_id, "vol-1");
        assert!(!response.attachment_handle.is_empty());

        let status = wait_terminal(&svc, "copy-1").await;
        assert_eq!(
            proto::VolumeCopyPhase::try_from(status.phase).unwrap(),
            proto::VolumeCopyPhase::Completed
        );
        assert_eq!(status.bytes_copied, original.len() as u64);
        assert_eq!(status.total_bytes, original.len() as u64);
        assert!(!status.source_digest.is_empty());
        assert_eq!(status.source_digest, status.dest_digest);
        assert!(status.error_code.is_empty());

        // Temp content matches and the source is retained.
        assert_eq!(std::fs::read(&temp).unwrap(), original);
        assert!(
            source.exists(),
            "the source must never be deleted by the copy"
        );

        // The copy mints the same digest an independent backend read computes.
        let backend = LocalFileBackend::new(root.path().to_path_buf());
        assert_eq!(
            digest_of(&source, "vol-1", &backend).await.display(),
            status.source_digest
        );
    }

    /// Equal size is not evidence: a same-size file with different bytes must
    /// produce a different CP-visible digest. Drives the digest engine
    /// directly (the copy itself cannot produce a mismatch without external
    /// corruption, which is the point).
    #[tokio::test]
    async fn equal_size_different_bytes_yield_different_cp_visible_digests() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.img");
        let decoy = root.path().join("decoy.img");
        let bytes = pattern(4096, 3);
        std::fs::write(&source, &bytes).unwrap();
        let same_size = mangled(bytes);
        std::fs::write(&decoy, &same_size).unwrap();
        assert_eq!(
            std::fs::metadata(&source).unwrap().len(),
            std::fs::metadata(&decoy).unwrap().len()
        );

        let backend = LocalFileBackend::new(root.path().to_path_buf());
        let source_digest = digest_of(&source, "vol-1", &backend).await;
        let decoy_digest = digest_of(&decoy, "vol-1", &backend).await;
        assert_eq!(source_digest.algorithm(), "sha256");
        assert_ne!(source_digest, decoy_digest);
        assert_ne!(source_digest.display(), decoy_digest.display());
    }

    #[tokio::test]
    async fn qcow2_source_is_refused_as_unsupported() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let source = root.path().join("source.img");
        let mut qcow = b"QFI\xfb".to_vec();
        qcow.extend_from_slice(&[0u8; 4092]);
        std::fs::write(&source, &qcow).unwrap();
        let temp = mount.join("vol-1.migr-abcd1234.img");

        let svc = service(root.path());
        let response = call_copy(
            &svc,
            copy_request("vol-1", "copy-1", &source, &mount, &temp, 1024),
        )
        .await;
        let result = response.result.expect("result must be present");
        assert_eq!(result.error_code, "UNIMPLEMENTED");
        assert!(
            result.human_summary.contains(UNSUPPORTED_CODE),
            "the refusal must name the contract code: {}",
            result.human_summary
        );
        assert!(!temp.exists(), "a refused copy must not create the temp");
    }

    #[tokio::test]
    async fn destination_outside_the_export_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let source = root.path().join("source.img");
        std::fs::write(&source, pattern(1024, 1)).unwrap();
        let outside = root.path().join("mnt/outside.img");

        let svc = service(root.path());
        let response = call_copy(
            &svc,
            copy_request("vol-1", "copy-1", &source, &mount, &outside, 1024),
        )
        .await;
        let result = response.result.expect("result must be present");
        assert_eq!(result.error_code, "INVALID_ARGUMENT");
        assert!(
            result.human_summary.contains("escapes nfs_mount_path"),
            "the refusal must name containment: {}",
            result.human_summary
        );
        assert!(!outside.exists());
    }

    #[tokio::test]
    async fn existing_temp_is_refused_with_already_exists() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let source = root.path().join("source.img");
        std::fs::write(&source, pattern(4096, 2)).unwrap();
        let temp = mount.join("vol-1.migr-abcd1234.img");
        std::fs::write(&temp, b"pre-existing temp").unwrap();

        let svc = service(root.path());
        let response = call_copy(
            &svc,
            copy_request("vol-1", "copy-1", &source, &mount, &temp, 1024),
        )
        .await;
        let result = response.result.expect("result must be present");
        assert_eq!(result.error_code, "ALREADY_EXISTS");
        assert_eq!(
            std::fs::read(&temp).unwrap(),
            b"pre-existing temp",
            "O_EXCL semantics: an existing temp is never truncated"
        );
    }

    #[tokio::test]
    async fn same_copy_id_replays_the_existing_status() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let source = root.path().join("source.img");
        std::fs::write(&source, pattern(2048, 5)).unwrap();
        let temp = mount.join("vol-1.migr-abcd1234.img");

        let svc = service(root.path());
        let request = copy_request("vol-1", "copy-1", &source, &mount, &temp, 512);
        let _ = call_copy(&svc, request.clone()).await;
        let first = wait_terminal(&svc, "copy-1").await;
        assert_eq!(
            proto::VolumeCopyPhase::try_from(first.phase).unwrap(),
            proto::VolumeCopyPhase::Completed
        );

        // Replay: same copy_id returns the recorded status; the already
        // verified temp is not recreated or truncated.
        let replay = call_copy(&svc, request).await;
        let replay_status = replay.status.expect("status must be present");
        assert_eq!(replay.copy_id, "copy-1");
        assert_eq!(replay_status.phase, first.phase);
        assert_eq!(replay_status.source_digest, first.source_digest);
        assert_eq!(replay_status.dest_digest, first.dest_digest);
    }

    #[tokio::test]
    async fn a_second_copy_id_for_a_live_volume_is_refused_as_busy() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let source = root.path().join("source.img");
        std::fs::write(&source, pattern(8 * 1024, 9)).unwrap();
        let temp_b = mount.join("vol-1.migr-bbbb2222.img");

        let svc = service(root.path());
        // Seed a live copy for the volume deterministically rather than racing
        // the background loop of a real one.
        svc.volume_copies()
            .admit(Arc::new(VolumeCopyTask::new(
                "vol-1".to_string(),
                "copy-a".to_string(),
                mount.join("vol-1.migr-aaaa1111.img"),
                "local-vol-1-seed".to_string(),
                8 * 1024,
            )))
            .await
            .unwrap();

        let second = call_copy(
            &svc,
            copy_request("vol-1", "copy-b", &source, &mount, &temp_b, 1),
        )
        .await;
        let result = second.result.expect("result must be present");
        assert_eq!(result.error_code, "CONFLICT");
        assert!(
            result.human_summary.contains(IN_PROGRESS_CODE),
            "the refusal must name the busy code: {}",
            result.human_summary
        );
        assert!(!temp_b.exists(), "a refused copy must not create its temp");
    }

    /// A same-size destination with different bytes must fail the copy with
    /// the contract's checksum code and quarantine the temp (never rename it).
    /// Drives `run_copy` directly with a destination handle that resolves to a
    /// decoy: the copy loop writes the real temp, then the destination digest
    /// is taken from the (equal-size, different-content) decoy.
    #[tokio::test]
    async fn digest_mismatch_marks_failed_and_quarantines_the_temp() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.img");
        let decoy = root.path().join("decoy.img");
        let temp = root.path().join("vol-1.migr-abcd1234.img");
        let bytes = pattern(4096, 21);
        std::fs::write(&source, &bytes).unwrap();
        std::fs::write(&decoy, mangled(bytes.clone())).unwrap();
        // `start_copy` normally creates and sizes the temp; `run_copy` is
        // driven directly here, so seed it.
        std::fs::write(&temp, vec![0u8; bytes.len()]).unwrap();
        assert_eq!(
            std::fs::metadata(&source).unwrap().len(),
            std::fs::metadata(&decoy).unwrap().len()
        );

        let backend = Arc::new(LocalFileBackend::new(root.path().to_path_buf()));
        let sessions = Arc::new(SessionTable::new());
        let source_handle = handle_for("vol-1", &source);
        sessions.upsert(Session {
            volume_id: "vol-1".to_string(),
            vm_id: None,
            attachment_handle: source_handle.clone(),
            export_kind: "volume-copy".to_string(),
            export_path: source.to_string_lossy().into_owned(),
            runtime_status: "copying".to_string(),
        });

        let task = Arc::new(VolumeCopyTask::new(
            "vol-1".to_string(),
            "copy-1".to_string(),
            temp.clone(),
            source_handle.clone(),
            bytes.len() as u64,
        ));
        run_copy(
            backend,
            sessions.clone(),
            task.clone(),
            CopyJob {
                volume_id: "vol-1".to_string(),
                source_handle,
                dest_handle: handle_for("vol-1", &decoy),
                temp_path: temp.clone(),
                size_bytes: bytes.len() as u64,
                chunk_bytes: 1024,
            },
        )
        .await;

        let status = status_proto(&task).await;
        assert_eq!(
            proto::VolumeCopyPhase::try_from(status.phase).unwrap(),
            proto::VolumeCopyPhase::Failed
        );
        assert_eq!(status.error_code, CHECKSUM_MISMATCH_CODE);
        assert!(
            status.error_message.contains(CHECKSUM_MISMATCH_CODE),
            "the failure must name the contract code: {}",
            status.error_message
        );
        assert_ne!(status.source_digest, status.dest_digest);
        assert_eq!(
            std::fs::read(&temp).unwrap(),
            bytes,
            "the copied bytes stay quarantined in the temp, never renamed"
        );
        assert_eq!(
            std::fs::read(&decoy).unwrap(),
            mangled(pattern(4096, 21)),
            "the copy never writes through the destination digest handle"
        );
        assert!(
            sessions.find_by_volume("vol-1").is_none(),
            "a failed copy releases the source session"
        );
    }

    /// D-E08-9: the CP compares the digests, then asks stord to rename the
    /// verified temp. The copy session stays live through the commit so a
    /// racing attach is still refused until the CP closes it.
    #[tokio::test]
    async fn commit_renames_the_verified_temp_and_replays_idempotently() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let source = root.path().join("source.img");
        let bytes = pattern(4096, 31);
        std::fs::write(&source, &bytes).unwrap();
        let temp = mount.join("vol-1.migr-abcd1234.img");
        let final_path = mount.join("vol-1.img");

        let svc = service(root.path());
        let _ = call_copy(
            &svc,
            copy_request("vol-1", "copy-1", &source, &mount, &temp, 1024),
        )
        .await;
        let status = wait_terminal(&svc, "copy-1").await;
        assert_eq!(
            proto::VolumeCopyPhase::try_from(status.phase).unwrap(),
            proto::VolumeCopyPhase::Completed
        );

        let first = StorageService::commit_volume_copy(
            &svc,
            Request::new(proto::CommitVolumeCopyRequest {
                copy_id: "copy-1".to_string(),
                final_dest: Some(nfs_locator(&mount, &final_path)),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(first.result.expect("result").error_code, "OK");
        assert_eq!(first.absolute_path, final_path.to_string_lossy());
        assert!(!temp.exists(), "the temp is renamed, not copied");
        assert_eq!(std::fs::read(&final_path).unwrap(), bytes);
        assert!(
            svc.sessions().find_by_volume("vol-1").is_some(),
            "the copy session stays live until the CP switches the locator"
        );

        // A lost response is retryable: the same final locator returns the
        // recorded path instead of ALREADY_EXISTS.
        let replay = StorageService::commit_volume_copy(
            &svc,
            Request::new(proto::CommitVolumeCopyRequest {
                copy_id: "copy-1".to_string(),
                final_dest: Some(nfs_locator(&mount, &final_path)),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(replay.result.expect("result").error_code, "OK");
        assert_eq!(replay.absolute_path, first.absolute_path);

        // A different final locator for the same copy is a caller bug.
        let other = StorageService::commit_volume_copy(
            &svc,
            Request::new(proto::CommitVolumeCopyRequest {
                copy_id: "copy-1".to_string(),
                final_dest: Some(nfs_locator(&mount, &mount.join("other.img"))),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(other.result.expect("result").error_code, "INVALID_ARGUMENT");
    }

    #[tokio::test]
    async fn commit_before_verification_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let temp = mount.join("vol-1.migr-abcd1234.img");
        std::fs::write(&temp, b"not verified").unwrap();
        let backend = LocalFileBackend::new(root.path().to_path_buf());
        let copies = VolumeCopyTable::new();
        copies
            .admit(Arc::new(VolumeCopyTask::new(
                "vol-1".to_string(),
                "copy-1".to_string(),
                temp.clone(),
                "local-vol-1-source".to_string(),
                12,
            )))
            .await
            .unwrap();
        let final_path = mount.join("vol-1.img");

        let error = commit_copy(
            &backend,
            &copies,
            "copy-1",
            &common_nfs_locator(&mount, &final_path),
        )
        .await
        .expect_err("an unverified copy must not be committed");
        match error {
            ChvError::Conflict { resource, .. } => {
                assert!(resource.contains(NOT_READY_CODE), "{resource}")
            }
            other => panic!("expected a typed not-ready conflict, got {other:?}"),
        }
        assert!(temp.exists(), "a refused commit must leave the temp");
        assert!(!final_path.exists());
    }

    #[tokio::test]
    async fn commit_never_overwrites_an_unrelated_final_file() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let source = root.path().join("source.img");
        std::fs::write(&source, pattern(1024, 4)).unwrap();
        let temp = mount.join("vol-1.migr-abcd1234.img");
        let final_path = mount.join("vol-1.img");
        std::fs::write(&final_path, b"someone else's volume").unwrap();

        let svc = service(root.path());
        let _ = call_copy(
            &svc,
            copy_request("vol-1", "copy-1", &source, &mount, &temp, 512),
        )
        .await;
        let _ = wait_terminal(&svc, "copy-1").await;

        let response = StorageService::commit_volume_copy(
            &svc,
            Request::new(proto::CommitVolumeCopyRequest {
                copy_id: "copy-1".to_string(),
                final_dest: Some(nfs_locator(&mount, &final_path)),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            response.result.expect("result").error_code,
            "ALREADY_EXISTS"
        );
        assert_eq!(
            std::fs::read(&final_path).unwrap(),
            b"someone else's volume",
            "rename must not clobber an existing final path"
        );
        assert!(temp.exists(), "the verified temp is retained on refusal");
    }

    #[tokio::test]
    async fn cancel_before_completion_reports_rolled_back_and_keeps_the_temp() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let source = root.path().join("source.img");
        std::fs::write(&source, pattern(64 * 1024, 11)).unwrap();
        let temp = mount.join("vol-1.migr-abcd1234.img");

        let svc = service(root.path());
        let _ = call_copy(
            &svc,
            copy_request("vol-1", "copy-1", &source, &mount, &temp, 1),
        )
        .await;

        let cancel = StorageService::cancel_volume_copy(
            &svc,
            Request::new(proto::CancelVolumeCopyRequest {
                copy_id: "copy-1".to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(cancel.error_code, "OK");

        let status = wait_terminal(&svc, "copy-1").await;
        assert_eq!(
            proto::VolumeCopyPhase::try_from(status.phase).unwrap(),
            proto::VolumeCopyPhase::RolledBack
        );
        assert!(
            temp.exists(),
            "the temp is left for the control-plane reaper on cancel"
        );
        assert!(source.exists(), "cancel must never touch the source");
    }

    #[tokio::test]
    async fn cancel_of_an_unknown_copy_is_not_found() {
        let root = tempfile::tempdir().unwrap();
        let svc = service(root.path());
        let result = StorageService::cancel_volume_copy(
            &svc,
            Request::new(proto::CancelVolumeCopyRequest {
                copy_id: "missing".to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(result.error_code, "NOT_FOUND");
    }

    #[tokio::test]
    async fn unknown_digest_algorithm_is_refused_not_misread() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let source = root.path().join("source.img");
        std::fs::write(&source, pattern(1024, 1)).unwrap();
        let temp = mount.join("vol-1.migr-abcd1234.img");

        let svc = service(root.path());
        let mut request = copy_request("vol-1", "copy-1", &source, &mount, &temp, 1024);
        request.options.as_mut().unwrap().digest_algo = "blake3".to_string();
        let response = call_copy(&svc, request).await;
        let result = response.result.expect("result must be present");
        assert_eq!(result.error_code, "UNIMPLEMENTED");
        assert!(result.human_summary.contains(UNSUPPORTED_CODE));
    }

    #[tokio::test]
    async fn the_final_path_is_refused_because_stord_only_writes_a_temp() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt/chv-shared");
        std::fs::create_dir_all(&mount).unwrap();
        let source = root.path().join("source.img");
        std::fs::write(&source, pattern(1024, 1)).unwrap();
        let final_path = mount.join("vol-1.img");

        let svc = service(root.path());
        let response = call_copy(
            &svc,
            copy_request("vol-1", "copy-1", &source, &mount, &final_path, 1024),
        )
        .await;
        let result = response.result.expect("result must be present");
        assert_eq!(result.error_code, "INVALID_ARGUMENT");
        assert!(!final_path.exists());
    }

    #[tokio::test]
    async fn registry_refuses_a_second_live_copy_and_reports_same_id_once() {
        let root = tempfile::tempdir().unwrap();
        let table = VolumeCopyTable::new();
        let first = Arc::new(VolumeCopyTask::new(
            "vol-1".to_string(),
            "copy-a".to_string(),
            root.path().join("a.img"),
            "handle-a".to_string(),
            1,
        ));
        table.admit(first.clone()).await.unwrap();

        let second = Arc::new(VolumeCopyTask::new(
            "vol-1".to_string(),
            "copy-b".to_string(),
            root.path().join("b.img"),
            "handle-b".to_string(),
            1,
        ));
        let error = table.admit(second).await.expect_err("busy volume");
        assert!(matches!(error, ChvError::Conflict { .. }));
        assert!(error.to_string().contains(IN_PROGRESS_CODE));

        // Same copy_id returns the existing task rather than a second one.
        let replay = Arc::new(VolumeCopyTask::new(
            "vol-1".to_string(),
            "copy-a".to_string(),
            root.path().join("a.img"),
            "handle-a".to_string(),
            1,
        ));
        let admitted = table.admit(replay).await.unwrap();
        assert!(Arc::ptr_eq(&admitted, &first));
        assert!(table.find_live_for_volume("vol-1").is_some());
    }
}
