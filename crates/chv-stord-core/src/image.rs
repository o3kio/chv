//! Issue #1208: bounded streamed qcow2 image upload and idempotent artifact
//! delete/reclaim for the local stord backend.
//!
//! Bytes are streamed directly to a hidden temp in `<runtime>/images`, hashed
//! incrementally, verified for magic/exact size/optional SHA-256, fsynced, and
//! atomically published with `RENAME_NOREPLACE` to the server-minted safe name
//! `<image_id>.qcow2`. The temp is removed on every error/cancel/drop. Durable
//! operation claims live in [`crate::store::SessionStore`].

use crate::store::{
    ImageDeleteClaimOutcome, ImageImportClaimOutcome, ImageImportClaimRecord, SessionStore,
};
use chv_errors::ChvError;
use chv_stord_api::chv_stord_api as proto;
use chv_stord_backends::local::{available_bytes_for_directory, rename_noreplace_image};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_stream::StreamExt;
use tonic::Status;

pub const MAX_IMAGE_BYTES: u64 = 100 * 1024 * 1024 * 1024;
pub const MAX_IMAGE_CHUNK_BYTES: usize = 8 * 1024 * 1024;
const IMAGE_DISK_RESERVE_BYTES: u64 = 1024 * 1024 * 1024;
const IMAGE_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const QCOW2_MAGIC: &[u8; 4] = b"QFI\xfb";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedImage {
    pub image_id: String,
    pub format: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub absolute_path: String,
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedImage {
    pub image_id: String,
    pub existed: bool,
    pub deleted: bool,
    pub replayed: bool,
    pub absolute_path: String,
}

fn precondition(code: &str, reason: impl Into<String>) -> ChvError {
    ChvError::Precondition {
        code: code.to_string(),
        reason: reason.into(),
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn validate_operation_id(operation_id: &str) -> Result<(), ChvError> {
    if operation_id.is_empty() || !chv_common::is_safe_id(operation_id) {
        return Err(ChvError::InvalidArgument {
            field: "operation_id".to_string(),
            reason: "operation_id must be a non-empty safe id".to_string(),
        });
    }
    Ok(())
}

fn validate_image_id(image_id: &str) -> Result<(), ChvError> {
    if image_id.is_empty()
        || !chv_common::is_safe_id(image_id)
        || image_id.contains('/')
        || image_id.contains('\\')
        || image_id.contains("..")
    {
        return Err(ChvError::InvalidArgument {
            field: "image_id".to_string(),
            reason: "image_id must be a single safe path component".to_string(),
        });
    }
    Ok(())
}

fn validate_format(format: &str) -> Result<(), ChvError> {
    if format != "qcow2" {
        return Err(ChvError::InvalidArgument {
            field: "format".to_string(),
            reason: "only format 'qcow2' is supported for streamed image upload".to_string(),
        });
    }
    Ok(())
}

fn validate_expected_size(expected_size_bytes: u64) -> Result<(), ChvError> {
    if expected_size_bytes == 0 {
        return Err(ChvError::InvalidArgument {
            field: "expected_size_bytes".to_string(),
            reason: "expected_size_bytes must be positive".to_string(),
        });
    }
    if expected_size_bytes > MAX_IMAGE_BYTES {
        return Err(ChvError::InvalidArgument {
            field: "expected_size_bytes".to_string(),
            reason: format!("expected_size_bytes exceeds the {MAX_IMAGE_BYTES} byte cap"),
        });
    }
    Ok(())
}

/// Normalize the optional expected SHA-256 to 64 lowercase hex characters.
/// Accepts bare hex or `sha256:<hex>`; refuses any other encoding.
pub fn normalize_expected_sha256(raw: &str) -> Result<String, ChvError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ChvError::InvalidArgument {
            field: "expected_sha256".to_string(),
            reason: "expected_sha256 must not be empty when supplied".to_string(),
        });
    }
    let hex_part = trimmed.strip_prefix("sha256:").unwrap_or(trimmed);
    if hex_part.len() != 64 || !hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(ChvError::InvalidArgument {
            field: "expected_sha256".to_string(),
            reason: "expected_sha256 must be 64 hex characters or sha256:<64 hex>".to_string(),
        });
    }
    Ok(hex_part.to_ascii_lowercase())
}

fn parameter_digest(
    image_id: &str,
    format: &str,
    expected_size_bytes: u64,
    normalized_expected_sha: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format.as_bytes());
    hasher.update([0]);
    hasher.update(image_id.as_bytes());
    hasher.update([0]);
    hasher.update(expected_size_bytes.to_string().as_bytes());
    hasher.update([0]);
    hasher.update(normalized_expected_sha.unwrap_or("").as_bytes());
    hex_lower(&hasher.finalize())
}

fn images_dir(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("images")
}

fn final_path(runtime_dir: &Path, image_id: &str) -> PathBuf {
    images_dir(runtime_dir).join(format!("{image_id}.qcow2"))
}

fn temp_path(runtime_dir: &Path, image_id: &str, operation_id: &str) -> PathBuf {
    images_dir(runtime_dir).join(format!(".upload-{image_id}-{operation_id}.part"))
}

fn ensure_local_backend(backend_id: &str) -> Result<(), ChvError> {
    if backend_id != "local" {
        return Err(precondition(
            "IMAGE_LOCAL_BACKEND_REQUIRED",
            format!(
                "streamed image upload/delete requires the local stord backend; node backend is '{backend_id}'"
            ),
        ));
    }
    Ok(())
}

fn local_io(reason: impl Into<String>) -> ChvError {
    ChvError::BackendUnavailable {
        backend: "local".to_string(),
        reason: reason.into(),
    }
}

fn prepare_images_dir(runtime_dir: &Path) -> Result<PathBuf, ChvError> {
    use std::os::unix::fs::PermissionsExt;
    let dir = images_dir(runtime_dir);
    let meta = std::fs::symlink_metadata(&dir);
    if let Err(e) = meta {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(local_io(format!(
                "failed to inspect images directory {}: {e}",
                dir.display()
            )));
        }
        std::fs::create_dir_all(&dir)
            .and_then(|_| {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            })
            .map_err(|e| {
                local_io(format!(
                    "failed to create images directory {}: {e}",
                    dir.display()
                ))
            })?;
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(|e| {
        local_io(format!(
            "failed to stat images directory {}: {e}",
            dir.display()
        ))
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(ChvError::AccessDenied {
            resource: dir.to_string_lossy().to_string(),
            reason: "images path must be a real directory, never a symlink".to_string(),
        });
    }
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    Ok(dir)
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// #1208: clears a still-pending import claim when a claimed import fails or
/// is cancelled before artifact publication. Disarmed once the artifact is
/// published so a crash/failed claim commit preserves pending adoption
/// evidence. Process crash skips Drop, preserving the same crash semantics.
struct ImportClaimGuard {
    store: SessionStore,
    operation_id: String,
    armed: bool,
}

impl ImportClaimGuard {
    fn new(store: SessionStore, operation_id: &str) -> Self {
        Self {
            store,
            operation_id: operation_id.to_string(),
            armed: true,
        }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
    fn is_armed(&self) -> bool {
        self.armed
    }
}

impl Drop for ImportClaimGuard {
    fn drop(&mut self) {
        if self.armed {
            let store = self.store.clone();
            let operation_id = self.operation_id.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = store.abort_image_import(&operation_id).await;
                });
            }
        }
    }
}

fn fsync_dir_best_effort(dir: &Path) {
    if let Ok(handle) = std::fs::File::open(dir) {
        let _ = handle.sync_all();
    }
}

async fn hash_existing_file(path: &Path) -> Result<(u64, String), ChvError> {
    let mut file = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .await
        .map_err(|e| local_io(format!("failed to open {}: {e}", path.display())))?;
    let meta = file
        .metadata()
        .await
        .map_err(|e| local_io(format!("failed to stat {}: {e}", path.display())))?;
    if !meta.file_type().is_file() {
        return Err(precondition(
            "IMAGE_ARTIFACT_UNSAFE",
            format!("image artifact {} is not a regular file", path.display()),
        ));
    }
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buf)
            .await
            .map_err(|e| local_io(format!("failed to read {}: {e}", path.display())))?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        hasher.update(&buf[..read]);
    }
    Ok((total, hex_lower(&hasher.finalize())))
}

fn check_headroom_available(available: u64, expected_size: u64) -> Result<(), ChvError> {
    let needed = expected_size.saturating_add(IMAGE_DISK_RESERVE_BYTES);
    if available < needed {
        return Err(precondition(
            "INSUFFICIENT_STORAGE",
            format!(
                "node image directory has {available} bytes available; upload requires \
                 {expected_size} bytes plus {IMAGE_DISK_RESERVE_BYTES} bytes headroom"
            ),
        ));
    }
    Ok(())
}

async fn check_headroom(dir: &Path, expected_size: u64) -> Result<(), ChvError> {
    let dir = dir.to_path_buf();
    let available = tokio::task::spawn_blocking(move || available_bytes_for_directory(&dir))
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })??;
    check_headroom_available(available, expected_size)
}

/// Stream a qcow2 image from `stream` into `<runtime>/images/<image_id>.qcow2`.
/// The first message must be `start`, chunks follow, and exactly one `finish`
/// terminates the stream. Cancellation/drop cleans the hidden temp.
pub async fn import_image<S>(
    backend_id: &str,
    runtime_dir: &Path,
    store: Option<&SessionStore>,
    mut stream: S,
) -> Result<ImportedImage, ChvError>
where
    S: tokio_stream::Stream<Item = Result<proto::ImportImageRequest, Status>> + Unpin,
{
    ensure_local_backend(backend_id)?;
    let store = store.ok_or_else(|| {
        precondition(
            "IMAGE_CLAIM_STORE_UNAVAILABLE",
            "stord durable claim store is not configured; refusing non-durable image upload",
        )
    })?;

    let first = tokio::time::timeout(IMAGE_IDLE_TIMEOUT, stream.next())
        .await
        .map_err(|_| {
            precondition(
                "UPLOAD_CANCELLED",
                "image upload idle timeout waiting for start",
            )
        })?
        .ok_or_else(|| precondition("UPLOAD_CANCELLED", "image upload stream ended before start"))?
        .map_err(|status| {
            precondition(
                "UPLOAD_CANCELLED",
                format!("image upload stream error: {status}"),
            )
        })?;
    let start = match first.payload {
        Some(proto::import_image_request::Payload::Start(start)) => start,
        _ => {
            return Err(ChvError::InvalidArgument {
                field: "image_upload".to_string(),
                reason: "first stream message must be start".to_string(),
            })
        }
    };
    let meta = start
        .meta
        .as_ref()
        .ok_or_else(|| ChvError::InvalidArgument {
            field: "meta".to_string(),
            reason: "missing meta".to_string(),
        })?;
    validate_operation_id(&meta.operation_id)?;
    validate_image_id(&start.image_id)?;
    validate_format(&start.format)?;
    validate_expected_size(start.expected_size_bytes)?;
    let expected_sha = if start.expected_sha256.trim().is_empty() {
        None
    } else {
        Some(normalize_expected_sha256(&start.expected_sha256)?)
    };

    let operation_id = meta.operation_id.as_str();
    let image_id = start.image_id.as_str();
    let expected_size = start.expected_size_bytes;
    let digest = parameter_digest(
        image_id,
        &start.format,
        expected_size,
        expected_sha.as_deref(),
    );
    let final_path = final_path(runtime_dir, image_id);
    let final_path_str = final_path.to_string_lossy().to_string();

    match store
        .begin_image_import(operation_id, image_id, &digest, expected_size)
        .await?
    {
        ImageImportClaimOutcome::Started => {}
        ImageImportClaimOutcome::Committed(record) => {
            return replay_committed_import(record, &start, &final_path, expected_sha.as_deref())
                .await;
        }
        ImageImportClaimOutcome::Pending(record) => {
            return adopt_pending_import(
                store,
                operation_id,
                record,
                &start,
                &final_path,
                expected_sha.as_deref(),
            )
            .await;
        }
    }

    let mut claim_guard = ImportClaimGuard::new(store.clone(), operation_id);
    let result = run_claimed_import(
        store,
        runtime_dir,
        &mut stream,
        &start,
        operation_id,
        image_id,
        expected_size,
        expected_sha.as_deref(),
        &final_path,
        &final_path_str,
        &mut claim_guard,
    )
    .await;
    match result {
        Ok(imported) => Ok(imported),
        Err(error) => {
            if claim_guard.is_armed() {
                claim_guard.disarm();
                let _ = store.abort_image_import(operation_id).await;
            }
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_claimed_import<S>(
    store: &SessionStore,
    runtime_dir: &Path,
    stream: &mut S,
    start: &proto::ImportImageStart,
    operation_id: &str,
    image_id: &str,
    expected_size: u64,
    expected_sha: Option<&str>,
    final_path: &Path,
    final_path_str: &str,
    claim_guard: &mut ImportClaimGuard,
) -> Result<ImportedImage, ChvError>
where
    S: tokio_stream::Stream<Item = Result<proto::ImportImageRequest, Status>> + Unpin,
{
    let _ = prepare_images_dir(runtime_dir)?;
    match tokio::fs::symlink_metadata(final_path).await {
        Ok(_) => {
            return Err(ChvError::AlreadyExists {
                resource: "image artifact".to_string(),
                id: final_path_str.to_string(),
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(local_io(format!(
                "failed to stat image target {}: {e}",
                final_path.display()
            )))
        }
    }
    check_headroom(&images_dir(runtime_dir), expected_size).await?;

    let tmp_path = temp_path(runtime_dir, image_id, operation_id);
    let mut tmp_guard = TempFileGuard::new(tmp_path.clone());
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp_path)
        .await
        .map_err(|e| local_io(format!("failed to create image temp: {e}")))?;

    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut magic_buf: Vec<u8> = Vec::with_capacity(4);
    let mut saw_finish = false;
    let mut finish_total: Option<u64> = None;

    loop {
        let next = match tokio::time::timeout(IMAGE_IDLE_TIMEOUT, stream.next()).await {
            Ok(Some(Ok(message))) => message,
            Ok(None) => {
                if saw_finish {
                    break;
                }
                return Err(precondition(
                    "UPLOAD_CANCELLED",
                    "image upload stream ended without finish",
                ));
            }
            Ok(Some(Err(status))) => {
                return Err(precondition(
                    "UPLOAD_CANCELLED",
                    format!(
                        "image upload stream error {}: {status}",
                        if saw_finish {
                            "after finish"
                        } else {
                            "before finish"
                        }
                    ),
                ))
            }
            Err(_) => {
                return Err(precondition(
                    "UPLOAD_CANCELLED",
                    "image upload idle timeout",
                ))
            }
        };
        match next.payload {
            Some(proto::import_image_request::Payload::Start(_)) => {
                return Err(ChvError::InvalidArgument {
                    field: "image_upload".to_string(),
                    reason: if saw_finish {
                        "trailing start message after finish".to_string()
                    } else {
                        "duplicate start message".to_string()
                    },
                })
            }
            Some(proto::import_image_request::Payload::Chunk(chunk)) => {
                if saw_finish {
                    return Err(ChvError::InvalidArgument {
                        field: "image_upload".to_string(),
                        reason: "trailing chunk message after finish".to_string(),
                    });
                }
                if chunk.len() > MAX_IMAGE_CHUNK_BYTES {
                    return Err(ChvError::InvalidArgument {
                        field: "chunk".to_string(),
                        reason: format!(
                            "chunk exceeds bounded max of {MAX_IMAGE_CHUNK_BYTES} bytes"
                        ),
                    });
                }
                if chunk.is_empty() {
                    continue;
                }
                total = total.checked_add(chunk.len() as u64).ok_or_else(|| {
                    precondition("IMAGE_SIZE_MISMATCH", "image upload size overflow")
                })?;
                if total > expected_size {
                    return Err(precondition(
                        "IMAGE_SIZE_MISMATCH",
                        format!(
                            "upload exceeded expected_size_bytes {expected_size} (got {total})"
                        ),
                    ));
                }
                if magic_buf.len() < 4 {
                    let need = 4 - magic_buf.len();
                    let take = need.min(chunk.len());
                    magic_buf.extend_from_slice(&chunk[..take]);
                    if magic_buf.len() == 4 && magic_buf.as_slice() != QCOW2_MAGIC {
                        return Err(precondition(
                            "INVALID_IMAGE_FORMAT",
                            "image bytes do not start with qcow2 magic QFI\\xfb",
                        ));
                    }
                }
                file.write_all(&chunk)
                    .await
                    .map_err(|e| map_write_error(e, "image upload write failed"))?;
                hasher.update(&chunk);
            }
            Some(proto::import_image_request::Payload::Finish(finish)) => {
                if saw_finish {
                    return Err(ChvError::InvalidArgument {
                        field: "image_upload".to_string(),
                        reason: "duplicate finish message".to_string(),
                    });
                }
                saw_finish = true;
                finish_total = Some(finish.total_size_bytes);
            }
            None => {
                return Err(precondition(
                    "UPLOAD_CANCELLED",
                    "image upload message has no payload",
                ))
            }
        }
    }

    if total < 4 || magic_buf.as_slice() != QCOW2_MAGIC {
        return Err(precondition(
            "INVALID_IMAGE_FORMAT",
            "image is too short or does not start with qcow2 magic QFI\\xfb",
        ));
    }
    if total != expected_size {
        return Err(precondition(
            "IMAGE_SIZE_MISMATCH",
            format!("uploaded {total} bytes but expected_size_bytes is {expected_size}"),
        ));
    }
    if let Some(declared_total) = finish_total {
        if declared_total != total {
            return Err(precondition(
                "IMAGE_SIZE_MISMATCH",
                format!("finish total_size_bytes {declared_total} does not match received {total}"),
            ));
        }
    }
    let computed_hex = hex_lower(&hasher.finalize());
    if let Some(expected) = expected_sha {
        if expected != computed_hex {
            return Err(precondition(
                "IMAGE_CHECKSUM_MISMATCH",
                "uploaded image bytes do not match expected_sha256",
            ));
        }
    }

    file.sync_all()
        .await
        .map_err(|e| local_io(format!("failed to fsync image temp: {e}")))?;
    drop(file);

    let rename_from = tmp_path.clone();
    let rename_to = final_path.to_path_buf();
    let dir = images_dir(runtime_dir);
    let publish = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        rename_noreplace_image(&rename_from, &rename_to)?;
        fsync_dir_best_effort(&dir);
        Ok(())
    })
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("spawn_blocking panicked: {e}"),
    })?;
    match publish {
        Ok(()) => {
            tmp_guard.disarm();
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(ChvError::AlreadyExists {
                resource: "image artifact".to_string(),
                id: final_path_str.to_string(),
            })
        }
        Err(e) => {
            return Err(local_io(format!(
                "failed to atomically publish image {}: {e}",
                final_path.display()
            )))
        }
    }

    // Artifact is published: preserve pending claim on commit failure/crash so
    // exact digest evidence can adopt it on replay.
    claim_guard.disarm();
    let prefixed_sha = format!("sha256:{computed_hex}");
    if let Err(error) = store
        .commit_image_import(operation_id, final_path_str, &prefixed_sha)
        .await
    {
        // The artifact was published but durable commit failed: surface an
        // ambiguous outcome rather than success. Pending replay can adopt only
        // with exact digest evidence when expected_sha256 was supplied.
        return Err(precondition(
            "OUTCOME_UNKNOWN",
            format!("image published but claim commit failed: {error}"),
        ));
    }

    Ok(ImportedImage {
        image_id: image_id.to_string(),
        format: start.format.clone(),
        size_bytes: total,
        sha256: prefixed_sha,
        absolute_path: final_path_str.to_string(),
        replayed: false,
    })
}

fn map_write_error(e: std::io::Error, context: &str) -> ChvError {
    match e.raw_os_error() {
        Some(libc::ENOSPC) | Some(libc::EDQUOT) => {
            precondition("INSUFFICIENT_STORAGE", format!("{context}: {e}"))
        }
        _ => local_io(format!("{context}: {e}")),
    }
}

async fn replay_committed_import(
    record: ImageImportClaimRecord,
    start: &proto::ImportImageStart,
    final_path: &Path,
    expected_sha: Option<&str>,
) -> Result<ImportedImage, ChvError> {
    if record.final_path.is_empty() {
        return Err(precondition(
            "IMAGE_UPLOAD_PENDING",
            "committed image claim has no recorded final path",
        ));
    }
    let recorded_path = PathBuf::from(&record.final_path);
    let meta = tokio::fs::symlink_metadata(&recorded_path)
        .await
        .map_err(|_| {
            precondition(
                "IMAGE_ARTIFACT_MISSING",
                format!(
                    "committed image artifact {} is missing; refusing false replay",
                    recorded_path.display()
                ),
            )
        })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(precondition(
            "IMAGE_ARTIFACT_UNSAFE",
            format!(
                "committed image artifact {} is not a regular file",
                recorded_path.display()
            ),
        ));
    }
    let recorded_hex = record
        .sha256
        .strip_prefix("sha256:")
        .unwrap_or(&record.sha256)
        .to_string();
    if expected_sha.is_some_and(|expected| expected != recorded_hex) {
        return Err(precondition(
            "IMAGE_CHECKSUM_MISMATCH",
            "committed image digest does not match expected_sha256",
        ));
    }
    let (actual_size, actual_hex) = hash_existing_file(&recorded_path).await?;
    if actual_size != record.expected_size_bytes || actual_hex != recorded_hex {
        return Err(precondition(
            "IMAGE_ARTIFACT_MISSING",
            format!(
                "committed image artifact {} no longer matches its recorded size/digest",
                recorded_path.display()
            ),
        ));
    }
    let _ = final_path;
    Ok(ImportedImage {
        image_id: record.image_id,
        format: start.format.clone(),
        size_bytes: record.expected_size_bytes,
        sha256: format!("sha256:{recorded_hex}"),
        absolute_path: record.final_path,
        replayed: true,
    })
}

async fn adopt_pending_import(
    store: &SessionStore,
    operation_id: &str,
    record: ImageImportClaimRecord,
    start: &proto::ImportImageStart,
    final_path: &Path,
    expected_sha: Option<&str>,
) -> Result<ImportedImage, ChvError> {
    // Only exact evidence may adopt a pending upload: final regular file with
    // the claimed size and a digest matching the caller-supplied expected
    // SHA-256. Without an expected digest there is not enough evidence to
    // distinguish a truncated/replaced file, so fail closed.
    let Some(expected) = expected_sha else {
        return Err(precondition(
            "IMAGE_UPLOAD_PENDING",
            "previous upload attempt for this operation is pending without enough digest evidence to adopt; use a new operation id",
        ));
    };
    let meta = tokio::fs::symlink_metadata(final_path).await.map_err(|_| {
        precondition(
            "IMAGE_UPLOAD_PENDING",
            "previous upload attempt for this operation is pending and no final artifact is present",
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(precondition(
            "IMAGE_UPLOAD_PENDING",
            "pending upload final path is not a regular file",
        ));
    }
    let (size, hex) = hash_existing_file(final_path).await?;
    if size != record.expected_size_bytes || hex != expected {
        return Err(precondition(
            "IMAGE_UPLOAD_PENDING",
            "pending upload final artifact does not match expected size/digest",
        ));
    }
    let path_str = final_path.to_string_lossy().to_string();
    let prefixed = format!("sha256:{hex}");
    store
        .commit_image_import(operation_id, &path_str, &prefixed)
        .await?;
    Ok(ImportedImage {
        image_id: record.image_id,
        format: start.format.clone(),
        size_bytes: size,
        sha256: prefixed,
        absolute_path: path_str,
        replayed: true,
    })
}

/// Idempotent safe delete/reclaim of `<runtime>/images/<image_id>.qcow2`.
pub async fn delete_image(
    backend_id: &str,
    runtime_dir: &Path,
    store: Option<&SessionStore>,
    meta: Option<&proto::Meta>,
    image_id: &str,
) -> Result<DeletedImage, ChvError> {
    ensure_local_backend(backend_id)?;
    let meta = meta.ok_or_else(|| ChvError::InvalidArgument {
        field: "meta".to_string(),
        reason: "missing meta".to_string(),
    })?;
    validate_operation_id(&meta.operation_id)?;
    validate_image_id(image_id)?;
    let store = store.ok_or_else(|| {
        precondition(
            "IMAGE_CLAIM_STORE_UNAVAILABLE",
            "stord durable claim store is not configured; refusing non-durable image delete",
        )
    })?;
    let _ = prepare_images_dir(runtime_dir)?;
    let final_path = final_path(runtime_dir, image_id);
    let final_path_str = final_path.to_string_lossy().to_string();

    let outcome = store
        .begin_image_delete(&meta.operation_id, image_id)
        .await?;
    match outcome {
        ImageDeleteClaimOutcome::Committed(record) => {
            if tokio::fs::symlink_metadata(&final_path).await.is_ok() {
                return Err(precondition(
                    "IMAGE_DELETE_REPLAY_CONFLICT",
                    "committed image delete replay found the artifact present again; refusing false success",
                ));
            }
            Ok(DeletedImage {
                image_id: image_id.to_string(),
                existed: record.existed,
                deleted: record.existed,
                replayed: true,
                absolute_path: record.final_path,
            })
        }
        ImageDeleteClaimOutcome::Pending(record) if record.artifact_removed => {
            let recorded_path = PathBuf::from(&record.final_path);
            if record.final_path.is_empty() || recorded_path != final_path {
                return Err(precondition(
                    "IMAGE_DELETE_REPLAY_CONFLICT",
                    "pending image delete removed marker carries an unexpected final path",
                ));
            }
            if tokio::fs::symlink_metadata(&final_path).await.is_ok() {
                return Err(precondition(
                    "IMAGE_DELETE_REPLAY_CONFLICT",
                    "image delete replay found the artifact present again after removal marker; refusing false success",
                ));
            }
            // The unlink side effect and truthful outcome were durably
            // recorded before the failed commit: finalize without re-removing.
            store
                .commit_image_delete(&meta.operation_id, &record.final_path, record.existed)
                .await?;
            Ok(DeletedImage {
                image_id: image_id.to_string(),
                existed: record.existed,
                deleted: record.existed,
                replayed: true,
                absolute_path: record.final_path,
            })
        }
        ImageDeleteClaimOutcome::Pending(record) if record.artifact_intent => {
            let recorded_path = PathBuf::from(&record.final_path);
            if record.final_path.is_empty() || recorded_path != final_path {
                return Err(precondition(
                    "IMAGE_DELETE_REPLAY_CONFLICT",
                    "pending image delete intent carries an unexpected final path",
                ));
            }
            let materialized = match tokio::fs::symlink_metadata(&final_path).await {
                Ok(metadata) => {
                    if metadata.file_type().is_symlink() || !metadata.is_file() {
                        return Err(precondition(
                            "IMAGE_ARTIFACT_UNSAFE",
                            "image artifact path is not a regular file; refusing delete",
                        ));
                    }
                    if !record.existed {
                        return Err(precondition(
                            "IMAGE_DELETE_REPLAY_CONFLICT",
                            "image delete replay found an artifact re-created after recording existed=false; refusing to delete it",
                        ));
                    }
                    match tokio::fs::remove_file(&final_path).await {
                        Ok(()) => true,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                        Err(e) => {
                            return Err(local_io(format!(
                                "failed to delete image artifact {}: {e}",
                                final_path.display()
                            )))
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(e) => {
                    return Err(local_io(format!(
                        "failed to inspect image artifact {}: {e}",
                        final_path.display()
                    )))
                }
            };
            if materialized {
                let dir = images_dir(runtime_dir);
                let _ = tokio::task::spawn_blocking(move || fsync_dir_best_effort(&dir)).await;
            }
            // Retain the observed `existed` recorded before the unlink, even
            // if the artifact is now absent because an earlier attempt crashed
            // between unlink and the removal marker.
            store
                .record_image_delete_removed(&meta.operation_id, &final_path_str, record.existed)
                .await?;
            store
                .commit_image_delete(&meta.operation_id, &final_path_str, record.existed)
                .await?;
            Ok(DeletedImage {
                image_id: image_id.to_string(),
                existed: record.existed,
                deleted: record.existed,
                replayed: true,
                absolute_path: final_path_str,
            })
        }
        ImageDeleteClaimOutcome::Pending(_) | ImageDeleteClaimOutcome::Started => {
            let existed = match tokio::fs::symlink_metadata(&final_path).await {
                Ok(metadata) => {
                    if metadata.file_type().is_symlink() || !metadata.is_file() {
                        return Err(precondition(
                            "IMAGE_ARTIFACT_UNSAFE",
                            "image artifact path is not a regular file; refusing delete",
                        ));
                    }
                    true
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(e) => {
                    return Err(local_io(format!(
                        "failed to inspect image artifact {}: {e}",
                        final_path.display()
                    )))
                }
            };
            // Persist the path and observed existence before the unlink side
            // effect so a crash after `remove_file` cannot lose the truthful
            // `existed` outcome or target the wrong path on replay.
            store
                .record_image_delete_intent(&meta.operation_id, &final_path_str, existed)
                .await?;
            if existed {
                match tokio::fs::remove_file(&final_path).await {
                    Ok(()) => {}
                    // Raced with another remover after the intent marker; the
                    // recorded `existed=true` remains the truthful outcome.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(local_io(format!(
                            "failed to delete image artifact {}: {e}",
                            final_path.display()
                        )))
                    }
                }
                let dir = images_dir(runtime_dir);
                let _ = tokio::task::spawn_blocking(move || fsync_dir_best_effort(&dir)).await;
            }
            store
                .record_image_delete_removed(&meta.operation_id, &final_path_str, existed)
                .await?;
            store
                .commit_image_delete(&meta.operation_id, &final_path_str, existed)
                .await?;
            Ok(DeletedImage {
                image_id: image_id.to_string(),
                existed,
                deleted: existed,
                replayed: false,
                absolute_path: final_path_str,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::IMAGE_PENDING_CLAIM_RETENTION_MS;
    use chv_stord_api::chv_stord_api::import_image_request::Payload;
    use tempfile::TempDir;

    fn meta(operation_id: &str) -> Option<proto::Meta> {
        Some(proto::Meta {
            operation_id: operation_id.to_string(),
            request_unix_ms: 0,
        })
    }

    fn start_msg(
        operation_id: &str,
        image_id: &str,
        format: &str,
        expected_size_bytes: u64,
        expected_sha256: &str,
    ) -> proto::ImportImageRequest {
        proto::ImportImageRequest {
            payload: Some(Payload::Start(proto::ImportImageStart {
                meta: meta(operation_id),
                image_id: image_id.to_string(),
                format: format.to_string(),
                expected_size_bytes,
                expected_sha256: expected_sha256.to_string(),
            })),
        }
    }

    fn chunk_msg(bytes: &[u8]) -> proto::ImportImageRequest {
        proto::ImportImageRequest {
            payload: Some(Payload::Chunk(bytes.to_vec())),
        }
    }

    fn finish_msg(total_size_bytes: u64) -> proto::ImportImageRequest {
        proto::ImportImageRequest {
            payload: Some(Payload::Finish(proto::ImportImageFinish {
                total_size_bytes,
            })),
        }
    }

    fn qcow2_payload(extra: &[u8]) -> Vec<u8> {
        let mut bytes = QCOW2_MAGIC.to_vec();
        bytes.extend_from_slice(extra);
        bytes
    }

    fn sha_hex(bytes: &[u8]) -> String {
        hex_lower(&Sha256::digest(bytes))
    }

    fn open_store(dir: &TempDir) -> SessionStore {
        SessionStore::new(&dir.path().join("stord.db")).unwrap()
    }

    fn stream(
        messages: Vec<proto::ImportImageRequest>,
    ) -> impl tokio_stream::Stream<Item = Result<proto::ImportImageRequest, Status>> + Unpin {
        tokio_stream::iter(messages.into_iter().map(Ok))
    }

    fn err_code(error: ChvError) -> String {
        match error {
            ChvError::Precondition { code, .. } => format!("precondition:{code}"),
            ChvError::InvalidArgument { field, .. } => format!("invalid:{field}"),
            ChvError::AlreadyExists { resource, .. } => format!("exists:{resource}"),
            ChvError::Conflict { resource, .. } => format!("conflict:{resource}"),
            other => format!("other:{other}"),
        }
    }

    fn assert_no_temp_or_final(dir: &TempDir, image_id: &str) {
        let images = dir.path().join("images");
        if !images.exists() {
            return;
        }
        let final_name = format!("{image_id}.qcow2");
        for entry in std::fs::read_dir(&images).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().to_string();
            assert_ne!(name, final_name, "final artifact must not exist");
            assert!(
                !name.ends_with(".part"),
                "temp upload file must be cleaned up, found {name}"
            );
        }
    }

    #[tokio::test]
    async fn import_streams_qcow2_to_server_minted_path_and_replays() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let payload = qcow2_payload(b"payload-bytes");
        let digest = sha_hex(&payload);
        let messages = vec![
            start_msg("op-1", "img-1", "qcow2", payload.len() as u64, &digest),
            chunk_msg(&payload[..5]),
            chunk_msg(&payload[5..]),
            finish_msg(payload.len() as u64),
        ];
        let imported = import_image("local", dir.path(), Some(&store), stream(messages))
            .await
            .unwrap();
        let expected_path = dir.path().join("images").join("img-1.qcow2");
        assert_eq!(imported.absolute_path, expected_path.to_string_lossy());
        assert_eq!(imported.size_bytes, payload.len() as u64);
        assert_eq!(imported.sha256, format!("sha256:{digest}"));
        assert!(!imported.replayed);
        assert_eq!(std::fs::read(&expected_path).unwrap(), payload);
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(&expected_path).unwrap().permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);
        assert_no_temp_or_final(&dir, "unrelated");

        let replay_messages = vec![
            start_msg("op-1", "img-1", "qcow2", payload.len() as u64, &digest),
            finish_msg(payload.len() as u64),
        ];
        let replayed = import_image("local", dir.path(), Some(&store), stream(replay_messages))
            .await
            .unwrap();
        assert!(replayed.replayed);
        assert_eq!(replayed.sha256, format!("sha256:{digest}"));

        // Same operation id with different parameters conflicts.
        let conflict = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![start_msg(
                "op-1",
                "img-1",
                "qcow2",
                (payload.len() + 1) as u64,
                "",
            )]),
        )
        .await
        .unwrap_err();
        assert!(err_code(conflict).starts_with("conflict:"));

        // Same image id under another operation id conflicts.
        let dup = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![start_msg(
                "op-2",
                "img-1",
                "qcow2",
                payload.len() as u64,
                "",
            )]),
        )
        .await
        .unwrap_err();
        assert!(err_code(dup).starts_with("exists:"));
    }

    #[tokio::test]
    async fn import_rejects_unsafe_ids_and_bad_parameters_without_writing() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        for bad_image in ["../escape", "a/b", "a\\b", "..", "", "bad id"] {
            let err = import_image(
                "local",
                dir.path(),
                Some(&store),
                stream(vec![start_msg("op-safe", bad_image, "qcow2", 8, "")]),
            )
            .await
            .unwrap_err();
            assert!(
                err_code(err).starts_with("invalid:"),
                "image_id={bad_image}"
            );
        }
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![start_msg("../op", "img-1", "qcow2", 8, "")]),
        )
        .await
        .unwrap_err();
        assert!(err_code(err).starts_with("invalid:"));

        let cases: Vec<(proto::ImportImageStart, &str)> = vec![
            (
                proto::ImportImageStart {
                    meta: meta("op-fmt"),
                    image_id: "img-fmt".to_string(),
                    format: "raw".to_string(),
                    expected_size_bytes: 8,
                    expected_sha256: String::new(),
                },
                "invalid:format",
            ),
            (
                proto::ImportImageStart {
                    meta: meta("op-zero"),
                    image_id: "img-zero".to_string(),
                    format: "qcow2".to_string(),
                    expected_size_bytes: 0,
                    expected_sha256: String::new(),
                },
                "invalid:expected_size_bytes",
            ),
            (
                proto::ImportImageStart {
                    meta: meta("op-big"),
                    image_id: "img-big".to_string(),
                    format: "qcow2".to_string(),
                    expected_size_bytes: MAX_IMAGE_BYTES + 1,
                    expected_sha256: String::new(),
                },
                "invalid:expected_size_bytes",
            ),
            (
                proto::ImportImageStart {
                    meta: meta("op-sha"),
                    image_id: "img-sha".to_string(),
                    format: "qcow2".to_string(),
                    expected_size_bytes: 8,
                    expected_sha256: "not-a-sha".to_string(),
                },
                "invalid:expected_sha256",
            ),
            (
                proto::ImportImageStart {
                    meta: None,
                    image_id: "img-meta".to_string(),
                    format: "qcow2".to_string(),
                    expected_size_bytes: 8,
                    expected_sha256: String::new(),
                },
                "invalid:meta",
            ),
        ];
        for (start, expected) in cases {
            let err = import_image(
                "local",
                dir.path(),
                Some(&store),
                stream(vec![proto::ImportImageRequest {
                    payload: Some(Payload::Start(start)),
                }]),
            )
            .await
            .unwrap_err();
            assert_eq!(err_code(err), expected);
        }
        assert!(!dir.path().join("images").exists());
    }

    #[tokio::test]
    async fn import_rejects_wrong_first_message_duplicate_start_and_chunk_violations() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![chunk_msg(b"abcd")]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "invalid:image_upload");

        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg("op-dup", "img-dup", "qcow2", 8, ""),
                start_msg("op-dup", "img-dup", "qcow2", 8, ""),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "invalid:image_upload");
        assert_no_temp_or_final(&dir, "img-dup");

        let oversized = vec![0u8; MAX_IMAGE_CHUNK_BYTES + 1];
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg("op-chunk", "img-chunk", "qcow2", oversized.len() as u64, ""),
                chunk_msg(&oversized),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "invalid:chunk");
        assert_no_temp_or_final(&dir, "img-chunk");
    }

    #[tokio::test]
    async fn import_verifies_magic_exact_size_finish_and_digest_and_cleans_temp() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let payload = qcow2_payload(b"0123456789");

        // Bad magic (first chunk carries non-qcow2 magic).
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg("op-magic", "img-magic", "qcow2", 10, ""),
                chunk_msg(b"NOTQCOW2!"),
                finish_msg(10),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:INVALID_IMAGE_FORMAT");
        assert_no_temp_or_final(&dir, "img-magic");

        // Too short / magic split across chunks but still mismatched.
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg("op-short", "img-short", "qcow2", 3, ""),
                chunk_msg(b"QFI"),
                finish_msg(3),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:INVALID_IMAGE_FORMAT");
        assert_no_temp_or_final(&dir, "img-short");

        // Exceeds declared expected size mid-stream.
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg("op-over", "img-over", "qcow2", 4, ""),
                chunk_msg(&payload),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_SIZE_MISMATCH");
        assert_no_temp_or_final(&dir, "img-over");

        // Fewer bytes than expected at finish.
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-under",
                    "img-under",
                    "qcow2",
                    (payload.len() + 1) as u64,
                    "",
                ),
                chunk_msg(&payload),
                finish_msg((payload.len() + 1) as u64),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_SIZE_MISMATCH");
        assert_no_temp_or_final(&dir, "img-under");

        // Finish total disagrees with bytes actually received.
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg("op-finish", "img-finish", "qcow2", payload.len() as u64, ""),
                chunk_msg(&payload),
                finish_msg(1),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_SIZE_MISMATCH");
        assert_no_temp_or_final(&dir, "img-finish");

        // Optional expected SHA-256 mismatch.
        let wrong_sha = sha_hex(b"different");
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-sha-mismatch",
                    "img-sha-mismatch",
                    "qcow2",
                    payload.len() as u64,
                    &wrong_sha,
                ),
                chunk_msg(&payload),
                finish_msg(payload.len() as u64),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_CHECKSUM_MISMATCH");
        assert_no_temp_or_final(&dir, "img-sha-mismatch");

        // Stream ends without finish cleans temp.
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-no-finish",
                    "img-no-finish",
                    "qcow2",
                    payload.len() as u64,
                    "",
                ),
                chunk_msg(&payload),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:UPLOAD_CANCELLED");
        assert_no_temp_or_final(&dir, "img-no-finish");

        // Stream error before finish cleans temp.
        let error_stream = tokio_stream::iter(vec![
            Ok(start_msg(
                "op-err",
                "img-err",
                "qcow2",
                payload.len() as u64,
                "",
            )),
            Ok(chunk_msg(&payload)),
            Err(Status::cancelled("client disconnected")),
        ]);
        let err = import_image("local", dir.path(), Some(&store), error_stream)
            .await
            .unwrap_err();
        assert_eq!(err_code(err), "precondition:UPLOAD_CANCELLED");
        assert_no_temp_or_final(&dir, "img-err");
    }

    #[tokio::test]
    async fn import_rejects_trailing_messages_and_stream_error_after_finish() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let payload = qcow2_payload(b"trailing-test");
        let digest = sha_hex(&payload);

        type TrailingCase<'a> = (
            &'a str,
            &'a str,
            Vec<Result<proto::ImportImageRequest, Status>>,
            &'a str,
        );
        let cases: Vec<TrailingCase<'_>> = vec![
            (
                "op-trail-chunk",
                "img-trail-chunk",
                vec![
                    Ok(start_msg(
                        "op-trail-chunk",
                        "img-trail-chunk",
                        "qcow2",
                        payload.len() as u64,
                        &digest,
                    )),
                    Ok(chunk_msg(&payload)),
                    Ok(finish_msg(payload.len() as u64)),
                    Ok(chunk_msg(b"x")),
                ],
                "invalid:image_upload",
            ),
            (
                "op-trail-dup-finish",
                "img-trail-dup-finish",
                vec![
                    Ok(start_msg(
                        "op-trail-dup-finish",
                        "img-trail-dup-finish",
                        "qcow2",
                        payload.len() as u64,
                        &digest,
                    )),
                    Ok(chunk_msg(&payload)),
                    Ok(finish_msg(payload.len() as u64)),
                    Ok(finish_msg(payload.len() as u64)),
                ],
                "invalid:image_upload",
            ),
            (
                "op-trail-start",
                "img-trail-start",
                vec![
                    Ok(start_msg(
                        "op-trail-start",
                        "img-trail-start",
                        "qcow2",
                        payload.len() as u64,
                        &digest,
                    )),
                    Ok(chunk_msg(&payload)),
                    Ok(finish_msg(payload.len() as u64)),
                    Ok(start_msg(
                        "op-trail-start",
                        "img-trail-start",
                        "qcow2",
                        payload.len() as u64,
                        &digest,
                    )),
                ],
                "invalid:image_upload",
            ),
            (
                "op-trail-err",
                "img-trail-err",
                vec![
                    Ok(start_msg(
                        "op-trail-err",
                        "img-trail-err",
                        "qcow2",
                        payload.len() as u64,
                        &digest,
                    )),
                    Ok(chunk_msg(&payload)),
                    Ok(finish_msg(payload.len() as u64)),
                    Err(Status::cancelled("client stream broke after finish")),
                ],
                "precondition:UPLOAD_CANCELLED",
            ),
        ];
        for (op, image, messages, expected) in cases {
            let err = import_image(
                "local",
                dir.path(),
                Some(&store),
                tokio_stream::iter(messages),
            )
            .await
            .unwrap_err();
            assert_eq!(err_code(err), expected, "case {op}");
            assert_no_temp_or_final(&dir, image);
            // Pre-publish rejection aborted the pending claim so a retry with
            // the same operation id can proceed.
            let retried = import_image(
                "local",
                dir.path(),
                Some(&store),
                stream(vec![
                    start_msg(op, image, "qcow2", payload.len() as u64, &digest),
                    chunk_msg(&payload),
                    finish_msg(payload.len() as u64),
                ]),
            )
            .await
            .unwrap();
            assert!(!retried.replayed, "retry {op}");
        }
    }

    #[tokio::test]
    async fn import_without_expected_digest_still_computes_and_stores_sha256() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let payload = qcow2_payload(b"no-expected-digest");
        let digest = sha_hex(&payload);

        let imported = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg("op-1", "img-1", "qcow2", payload.len() as u64, ""),
                chunk_msg(&payload),
                finish_msg(payload.len() as u64),
            ]),
        )
        .await
        .unwrap();
        assert_eq!(imported.sha256, format!("sha256:{digest}"));

        // Replay with a supplied expected digest that differs from recorded
        // must fail closed rather than report success.
        let wrong_sha = sha_hex(b"other");
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![start_msg(
                "op-1",
                "img-1",
                "qcow2",
                payload.len() as u64,
                &wrong_sha,
            )]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "conflict:image import operation");
    }

    #[tokio::test]
    async fn pre_publish_failure_aborts_pending_claim_and_allows_retry() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let payload = qcow2_payload(b"abort-pending");
        let digest = sha_hex(&payload);

        // Stream ends without finish: deterministic pre-publish error must
        // abort the pending claim so the operation/image id is not poisoned.
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-pending-no-sha",
                    "img-pending-a",
                    "qcow2",
                    payload.len() as u64,
                    "",
                ),
                chunk_msg(&payload),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:UPLOAD_CANCELLED");
        assert_no_temp_or_final(&dir, "img-pending-a");

        // Retry the same operation id succeeds instead of reporting pending.
        let retried = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-pending-no-sha",
                    "img-pending-a",
                    "qcow2",
                    payload.len() as u64,
                    &digest,
                ),
                chunk_msg(&payload),
                finish_msg(payload.len() as u64),
            ]),
        )
        .await
        .unwrap();
        assert!(!retried.replayed);
        assert_eq!(retried.sha256, format!("sha256:{digest}"));

        // Digest mismatch before publish also aborts its pending claim.
        let wrong_sha = sha_hex(b"wrong");
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-bad-digest",
                    "img-bad-digest",
                    "qcow2",
                    payload.len() as u64,
                    &wrong_sha,
                ),
                chunk_msg(&payload),
                finish_msg(payload.len() as u64),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_CHECKSUM_MISMATCH");
        assert_no_temp_or_final(&dir, "img-bad-digest");
        let retried_bad = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-bad-digest",
                    "img-bad-digest",
                    "qcow2",
                    payload.len() as u64,
                    &digest,
                ),
                chunk_msg(&payload),
                finish_msg(payload.len() as u64),
            ]),
        )
        .await
        .unwrap();
        assert!(!retried_bad.replayed);
    }

    #[tokio::test]
    async fn cancelled_import_drop_aborts_pending_claim_and_allows_retry() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let payload = qcow2_payload(b"drop-abort");
        let digest = sha_hex(&payload);
        let start = start_msg(
            "op-drop",
            "img-drop",
            "qcow2",
            payload.len() as u64,
            &digest,
        );
        let stalled = tokio_stream::iter(vec![Ok(start)]).chain(tokio_stream::pending());
        let timed_out = tokio::time::timeout(
            Duration::from_millis(25),
            import_image("local", dir.path(), Some(&store), stalled),
        )
        .await;
        assert!(timed_out.is_err(), "stalled stream should time out");
        // Let the spawned abort task run after the import future was dropped.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_no_temp_or_final(&dir, "img-drop");

        let retried = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-drop",
                    "img-drop",
                    "qcow2",
                    payload.len() as u64,
                    &digest,
                ),
                chunk_msg(&payload),
                finish_msg(payload.len() as u64),
            ]),
        )
        .await
        .unwrap();
        assert!(!retried.replayed);
        assert_eq!(retried.sha256, format!("sha256:{digest}"));
    }

    #[tokio::test]
    async fn ambiguous_post_publish_claim_requires_exact_digest_to_adopt() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let payload = qcow2_payload(b"pending-adopt");
        let digest = sha_hex(&payload);
        let db_path = dir.path().join("stord.db");
        let final_path = dir.path().join("images").join("img-pending.qcow2");
        let no_sha_path = dir.path().join("images").join("img-pending-nosha.qcow2");

        // Inject a commit failure AFTER the artifact is published so the
        // pending claim remains as crash/adoption evidence.
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TRIGGER fail_import_commit BEFORE UPDATE OF state ON image_import_claims \
                 WHEN NEW.state = 'committed' BEGIN SELECT RAISE(ABORT, 'injected commit failure'); END;",
            )
            .unwrap();
        }
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-pending",
                    "img-pending",
                    "qcow2",
                    payload.len() as u64,
                    &digest,
                ),
                chunk_msg(&payload),
                finish_msg(payload.len() as u64),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:OUTCOME_UNKNOWN");
        assert!(final_path.exists(), "published artifact is preserved");

        // An attempt started without an expected digest preserves its pending
        // ambiguity too, and cannot be adopted later because no digest
        // evidence was ever bound into the operation parameters.
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-pending-nosha",
                    "img-pending-nosha",
                    "qcow2",
                    payload.len() as u64,
                    "",
                ),
                chunk_msg(&payload),
                finish_msg(payload.len() as u64),
            ]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:OUTCOME_UNKNOWN");
        assert!(no_sha_path.exists());
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch("DROP TRIGGER fail_import_commit;")
                .unwrap();
        }
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![start_msg(
                "op-pending-nosha",
                "img-pending-nosha",
                "qcow2",
                payload.len() as u64,
                "",
            )]),
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_UPLOAD_PENDING");

        // Changing the expected digest for the same operation is rejected by
        // the durable parameter-binding conflict path.
        let wrong_sha = sha_hex(b"wrong-pending");
        let err = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![start_msg(
                "op-pending",
                "img-pending",
                "qcow2",
                payload.len() as u64,
                &wrong_sha,
            )]),
        )
        .await
        .unwrap_err();
        assert!(err_code(err).starts_with("conflict:"));

        // Exact digest evidence adopts the pending artifact without rewriting.
        let before_inode =
            std::os::unix::fs::MetadataExt::ino(&std::fs::symlink_metadata(&final_path).unwrap());
        let adopted = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![start_msg(
                "op-pending",
                "img-pending",
                "qcow2",
                payload.len() as u64,
                &digest,
            )]),
        )
        .await
        .unwrap();
        assert!(adopted.replayed);
        assert_eq!(adopted.sha256, format!("sha256:{digest}"));
        assert_eq!(adopted.absolute_path, final_path.to_string_lossy());
        let after_inode =
            std::os::unix::fs::MetadataExt::ino(&std::fs::symlink_metadata(&final_path).unwrap());
        assert_eq!(
            before_inode, after_inode,
            "adoption must not rewrite artifact"
        );
    }

    #[tokio::test]
    async fn stale_pending_import_claim_expires_and_can_be_reclaimed() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let db_path = dir.path().join("stord.db");
        let payload = qcow2_payload(b"stale-import");
        let digest = sha_hex(&payload);

        // Simulate an unresolved pending row left beyond the bounded TTL.
        store
            .begin_image_import(
                "op-stale",
                "img-stale",
                &parameter_digest_dummy(),
                payload.len() as u64,
            )
            .await
            .unwrap();
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            let stale = chv_common::now_unix_ms() - (IMAGE_PENDING_CLAIM_RETENTION_MS + 60_000);
            conn.execute(
                "UPDATE image_import_claims SET updated_unix_ms = ?1 WHERE operation_id = 'op-stale'",
                [stale],
            )
            .unwrap();
        }
        // A new operation can claim the image id because the stale pending
        // row is pruned atomically at claim time.
        let imported = import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-fresh",
                    "img-stale",
                    "qcow2",
                    payload.len() as u64,
                    &digest,
                ),
                chunk_msg(&payload),
                finish_msg(payload.len() as u64),
            ]),
        )
        .await
        .unwrap();
        assert!(!imported.replayed);
        let stale_rows: i64 = rusqlite::Connection::open(&db_path)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM image_import_claims WHERE operation_id = 'op-stale'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stale_rows, 0, "expired pending claim must be pruned");
    }

    #[tokio::test]
    async fn delete_replay_after_unlink_succeeds_but_commit_fails_is_truthful() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let payload = qcow2_payload(b"delete-crash");
        import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-import-crash",
                    "img-del-crash",
                    "qcow2",
                    payload.len() as u64,
                    "",
                ),
                chunk_msg(&payload),
                finish_msg(payload.len() as u64),
            ]),
        )
        .await
        .unwrap();
        let final_path = dir.path().join("images").join("img-del-crash.qcow2");
        assert!(final_path.exists());
        let db_path = dir.path().join("stord.db");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TRIGGER fail_delete_commit BEFORE UPDATE OF state ON image_delete_claims \
                 WHEN NEW.state = 'committed' BEGIN SELECT RAISE(ABORT, 'injected delete commit failure'); END;",
            )
            .unwrap();
        }

        // Unlink succeeds and the intermediate removal marker is durable, but
        // final commit fails.
        let err = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-crash").as_ref(),
            "img-del-crash",
        )
        .await
        .unwrap_err();
        let code = err_code(err);
        assert!(code.starts_with("other:"), "got {code}");
        assert!(!final_path.exists(), "artifact was unlinked");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            let (state, removed, existed): (String, i64, i64) = conn
                .query_row(
                    "SELECT state, artifact_removed, existed FROM image_delete_claims \
                     WHERE operation_id = 'op-del-crash'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!(state, "pending");
            assert_eq!(removed, 1);
            assert_eq!(existed, 1);
            conn.execute_batch("DROP TRIGGER fail_delete_commit;")
                .unwrap();
        }

        // Replay after restart reports truthful deletion without re-removing.
        drop(store);
        let store = open_store(&dir);
        let replay = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-crash").as_ref(),
            "img-del-crash",
        )
        .await
        .unwrap();
        assert!(replay.replayed);
        assert!(replay.existed);
        assert!(replay.deleted);
        assert_eq!(replay.absolute_path, final_path.to_string_lossy());
        let state: String = rusqlite::Connection::open(&db_path)
            .unwrap()
            .query_row(
                "SELECT state FROM image_delete_claims WHERE operation_id = 'op-del-crash'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "committed");

        // A marker claiming removal is not tracked as false success if the
        // artifact path reappears before replay.
        drop(store);
        let store = open_store(&dir);
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute(
                "UPDATE image_delete_claims SET state = 'pending', artifact_removed = 1 \
                 WHERE operation_id = 'op-del-crash'",
                [],
            )
            .unwrap();
        }
        std::fs::write(&final_path, &payload).unwrap();
        let err = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-crash").as_ref(),
            "img-del-crash",
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_DELETE_REPLAY_CONFLICT");
        std::fs::remove_file(&final_path).unwrap();
    }

    #[tokio::test]
    async fn delete_crash_after_unlink_before_removed_marker_replays_with_recorded_existence() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let payload = qcow2_payload(b"delete-intent-crash");
        import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-import-intent",
                    "img-del-intent",
                    "qcow2",
                    payload.len() as u64,
                    "",
                ),
                chunk_msg(&payload),
                finish_msg(payload.len() as u64),
            ]),
        )
        .await
        .unwrap();
        let final_path = dir.path().join("images").join("img-del-intent.qcow2");
        assert!(final_path.exists());
        let db_path = dir.path().join("stord.db");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TRIGGER fail_delete_removed_marker \
                 BEFORE UPDATE OF artifact_removed ON image_delete_claims \
                 WHEN NEW.artifact_removed = 1 \
                 BEGIN SELECT RAISE(ABORT, 'injected removed marker failure'); END;",
            )
            .unwrap();
        }

        // The intent marker is durable, `remove_file` succeeds, and then the
        // process "crashes" before recording `artifact_removed`.
        let err = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-intent").as_ref(),
            "img-del-intent",
        )
        .await
        .unwrap_err();
        assert!(err_code(err).starts_with("other:"), "unexpected error");
        assert!(!final_path.exists(), "artifact was unlinked");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            let (state, intent, removed, existed, recorded_path): (String, i64, i64, i64, String) =
                conn.query_row(
                    "SELECT state, artifact_intent, artifact_removed, existed, final_path \
                     FROM image_delete_claims WHERE operation_id = 'op-del-intent'",
                    [],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .unwrap();
            assert_eq!(state, "pending");
            assert_eq!(intent, 1);
            assert_eq!(removed, 0);
            assert_eq!(existed, 1);
            assert_eq!(recorded_path, final_path.to_string_lossy());
            conn.execute_batch("DROP TRIGGER fail_delete_removed_marker;")
                .unwrap();
        }

        // Restart and replay: verify the unlink and retain the original
        // `existed=true` observation instead of reporting a fresh deletion.
        drop(store);
        let store = open_store(&dir);
        let replay = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-intent").as_ref(),
            "img-del-intent",
        )
        .await
        .unwrap();
        assert!(replay.replayed);
        assert!(replay.existed);
        assert!(replay.deleted);
        assert_eq!(replay.absolute_path, final_path.to_string_lossy());
        let state: String = rusqlite::Connection::open(&db_path)
            .unwrap()
            .query_row(
                "SELECT state FROM image_delete_claims WHERE operation_id = 'op-del-intent'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "committed");
    }

    #[tokio::test]
    async fn delete_intent_replay_preserves_existed_false_and_refuses_recreated_artifact() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let final_path = dir.path().join("images").join("img-del-absent.qcow2");
        let _ = prepare_images_dir(dir.path()).unwrap();
        assert!(!final_path.exists());
        let db_path = dir.path().join("stord.db");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TRIGGER fail_absent_removed_marker \
                 BEFORE UPDATE OF artifact_removed ON image_delete_claims \
                 WHEN NEW.artifact_removed = 1 \
                 BEGIN SELECT RAISE(ABORT, 'injected removed marker failure'); END;",
            )
            .unwrap();
        }

        let err = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-absent").as_ref(),
            "img-del-absent",
        )
        .await
        .unwrap_err();
        assert!(err_code(err).starts_with("other:"), "unexpected error");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            let (intent, removed, existed): (i64, i64, i64) = conn
                .query_row(
                    "SELECT artifact_intent, artifact_removed, existed \
                     FROM image_delete_claims WHERE operation_id = 'op-del-absent'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!(intent, 1);
            assert_eq!(removed, 0);
            assert_eq!(existed, 0);
            conn.execute_batch("DROP TRIGGER fail_absent_removed_marker;")
                .unwrap();
        }

        // An artifact re-created after `existed=false` is not ours to delete.
        std::fs::write(&final_path, b"recreated").unwrap();
        let err = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-absent").as_ref(),
            "img-del-absent",
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_DELETE_REPLAY_CONFLICT");
        assert!(final_path.exists(), "recreated artifact must be preserved");
        let state: String = rusqlite::Connection::open(&db_path)
            .unwrap()
            .query_row(
                "SELECT state FROM image_delete_claims WHERE operation_id = 'op-del-absent'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "pending");

        std::fs::remove_file(&final_path).unwrap();
        let replay = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-absent").as_ref(),
            "img-del-absent",
        )
        .await
        .unwrap();
        assert!(replay.replayed);
        assert!(!replay.existed);
        assert!(!replay.deleted);
        assert_eq!(replay.absolute_path, final_path.to_string_lossy());
    }

    #[tokio::test]
    async fn stale_pending_delete_claim_expires_and_can_be_reclaimed() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let payload = qcow2_payload(b"stale-delete");
        import_image(
            "local",
            dir.path(),
            Some(&store),
            stream(vec![
                start_msg(
                    "op-import-stale-del",
                    "img-stale-del",
                    "qcow2",
                    payload.len() as u64,
                    "",
                ),
                chunk_msg(&payload),
                finish_msg(payload.len() as u64),
            ]),
        )
        .await
        .unwrap();
        let db_path = dir.path().join("stord.db");
        store
            .begin_image_delete("op-del-stale", "img-stale-del")
            .await
            .unwrap();
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            let stale = chv_common::now_unix_ms() - (IMAGE_PENDING_CLAIM_RETENTION_MS + 60_000);
            conn.execute(
                "UPDATE image_delete_claims SET updated_unix_ms = ?1 WHERE operation_id = 'op-del-stale'",
                [stale],
            )
            .unwrap();
        }
        let deleted = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-fresh").as_ref(),
            "img-stale-del",
        )
        .await
        .unwrap();
        assert!(deleted.existed && deleted.deleted);
        let stale_rows: i64 = rusqlite::Connection::open(&db_path)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM image_delete_claims WHERE operation_id = 'op-del-stale'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stale_rows, 0, "expired pending delete claim must be pruned");
    }

    fn parameter_digest_dummy() -> String {
        "v1:dummy".to_string()
    }

    #[tokio::test]
    async fn import_and_delete_require_local_backend_and_store() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir);
        let err = import_image("ceph", dir.path(), Some(&store), stream(vec![]))
            .await
            .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_LOCAL_BACKEND_REQUIRED");

        let err = delete_image(
            "nfs",
            dir.path(),
            Some(&store),
            meta("op-del").as_ref(),
            "img-1",
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_LOCAL_BACKEND_REQUIRED");

        let err = import_image("local", dir.path(), None, stream(vec![]))
            .await
            .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_CLAIM_STORE_UNAVAILABLE");

        let err = delete_image("local", dir.path(), None, meta("op-del").as_ref(), "img-1")
            .await
            .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_CLAIM_STORE_UNAVAILABLE");
    }

    #[tokio::test]
    async fn delete_is_idempotent_durable_across_restart_and_rejects_unsafe_artifacts() {
        let dir = TempDir::new().unwrap();
        let payload = qcow2_payload(b"delete-me");
        {
            let store = open_store(&dir);
            import_image(
                "local",
                dir.path(),
                Some(&store),
                stream(vec![
                    start_msg("op-import", "img-del", "qcow2", payload.len() as u64, ""),
                    chunk_msg(&payload),
                    finish_msg(payload.len() as u64),
                ]),
            )
            .await
            .unwrap();
        }
        let final_path = dir.path().join("images").join("img-del.qcow2");
        assert!(final_path.exists());

        // Restart: fresh store over the same SQLite DB converges.
        let store = open_store(&dir);
        let deleted = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-1").as_ref(),
            "img-del",
        )
        .await
        .unwrap();
        assert!(deleted.existed);
        assert!(deleted.deleted);
        assert!(!deleted.replayed);
        assert!(!final_path.exists());

        // Replay same operation id is idempotent success even after restart.
        drop(store);
        let store = open_store(&dir);
        let replay = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-1").as_ref(),
            "img-del",
        )
        .await
        .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.existed, deleted.existed);
        assert_eq!(replay.absolute_path, deleted.absolute_path);

        // New operation on absent artifact is truthful no-op.
        let absent = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-2").as_ref(),
            "img-del",
        )
        .await
        .unwrap();
        assert!(!absent.existed);
        assert!(!absent.deleted);
        assert!(!absent.replayed);

        // Same operation id targeting another image conflicts.
        let err = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-1").as_ref(),
            "img-other",
        )
        .await
        .unwrap_err();
        assert!(err_code(err).starts_with("conflict:"));

        // Committed replay refuses false success if the artifact reappears.
        std::fs::write(&final_path, &payload).unwrap();
        let err = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-1").as_ref(),
            "img-del",
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_DELETE_REPLAY_CONFLICT");
        std::fs::remove_file(&final_path).unwrap();

        // Symlink at artifact path is refused and left untouched.
        let target = dir.path().join("outside.txt");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, &final_path).unwrap();
        let err = delete_image(
            "local",
            dir.path(),
            Some(&store),
            meta("op-del-symlink").as_ref(),
            "img-del",
        )
        .await
        .unwrap_err();
        assert_eq!(err_code(err), "precondition:IMAGE_ARTIFACT_UNSAFE");
        assert!(target.exists());
        assert!(std::fs::symlink_metadata(&final_path)
            .unwrap()
            .file_type()
            .is_symlink());
        std::fs::remove_file(&final_path).unwrap();

        // Unsafe image ids are refused.
        for bad in ["../x", "a/b", "..", ""] {
            let err = delete_image(
                "local",
                dir.path(),
                Some(&store),
                meta("op-bad-id").as_ref(),
                bad,
            )
            .await
            .unwrap_err();
            assert!(err_code(err).starts_with("invalid:"));
        }
    }

    #[test]
    fn headroom_accounting_and_write_error_mapping_are_bounded() {
        let err = map_write_error(std::io::Error::from_raw_os_error(libc::ENOSPC), "write");
        assert_eq!(err_code(err), "precondition:INSUFFICIENT_STORAGE");
        let err = map_write_error(std::io::Error::from_raw_os_error(libc::EDQUOT), "write");
        assert_eq!(err_code(err), "precondition:INSUFFICIENT_STORAGE");
        let err = map_write_error(std::io::Error::from_raw_os_error(libc::EIO), "write");
        assert!(err_code(err).starts_with("other:"));
        assert_eq!(
            IMAGE_DISK_RESERVE_BYTES,
            1024 * 1024 * 1024,
            "disk headroom reserve is pinned at 1 GiB"
        );
        assert!(
            (MAX_IMAGE_BYTES as usize) > MAX_IMAGE_CHUNK_BYTES,
            "streamed chunk bound stays far below the 100 GiB per-image cap"
        );
        assert!(check_headroom_available(IMAGE_DISK_RESERVE_BYTES + 8, 8).is_ok());
        let err = check_headroom_available(IMAGE_DISK_RESERVE_BYTES + 7, 8).unwrap_err();
        assert_eq!(err_code(err), "precondition:INSUFFICIENT_STORAGE");
        let err = check_headroom_available(0, 0).unwrap_err();
        assert_eq!(err_code(err), "precondition:INSUFFICIENT_STORAGE");
    }
}
