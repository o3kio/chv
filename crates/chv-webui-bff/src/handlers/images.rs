use axum::{extract::State, response::Json};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

use cellhv_core_types::{
    BootArtifactMediaType, BootArtifactRef, BootArtifactSetManifest, BootArtifactSetRef,
};
use chv_boot_artifacts::{
    boot_artifact_store_for_runtime_dir, current_boot_architecture, BootArtifactStore,
    MAX_BOOT_ARTIFACT_BYTES,
};

use crate::audit::{commit_adopted_mutation, AuditTicket};
use crate::router::AppState;
use crate::BffError;

pub async fn list_images(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let page = payload
        .get("page")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .max(1);
    let page_size = payload
        .get("page_size")
        .and_then(|v| v.as_u64())
        .unwrap_or(50)
        .clamp(1, 200);
    let offset = (page - 1) * page_size;
    let total_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM images WHERE status != 'deleted'")
            .fetch_one(&state.pool)
            .await
            .map_err(|e| BffError::Internal(format!("failed to count images: {}", e)))?;
    let total_pages = (total_count as u64).div_ceil(page_size);

    let rows = sqlx::query_as::<_, ImageRow>(
        r#"
        SELECT
            image_id,
            display_name AS name,
            CASE WHEN size_bytes IS NULL THEN ''
                 WHEN size_bytes >= 1073741824 THEN printf('%.1f GiB', CAST(size_bytes AS REAL)/1073741824.0)
                 WHEN size_bytes >= 1048576 THEN printf('%.1f MiB', CAST(size_bytes AS REAL)/1048576.0)
                 WHEN size_bytes >= 1024 THEN printf('%.1f KiB', CAST(size_bytes AS REAL)/1024.0)
                 ELSE printf('%d B', size_bytes) END AS size,
            status,
            COALESCE(os, '') AS os,
            COALESCE(version, '') AS version,
            usage_count,
            updated_at AS last_updated,
            boot_firmware_capable,
            boot_direct_kernel_capable
        FROM images
        WHERE status != 'deleted'
        ORDER BY updated_at DESC
        LIMIT ? OFFSET ?
        "#,
    )
    .bind(page_size as i64)
    .bind(offset as i64)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to list images: {}", e)))?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "image_id": r.image_id,
                "name": r.name,
                "size": r.size,
                "status": r.status,
                "os": r.os,
                "version": r.version,
                "usage_count": r.usage_count,
                "last_updated": r.last_updated,
                "boot_capabilities": {
                    "firmware": r.boot_firmware_capable != 0,
                    "direct_kernel": r.boot_direct_kernel_capable != 0,
                },
                "boot_firmware_capable": r.boot_firmware_capable != 0,
                "boot_direct_kernel_capable": r.boot_direct_kernel_capable != 0,
            })
        })
        .collect();

    Ok(Json(json!({
        "items": items,
        "page": {
            "page": page,
            "page_size": page_size,
            "total_items": total_count,
            "total_pages": total_pages,
        },
        "filters": {
            "applied": {}
        },
    })))
}

/// Canonical form for image source URLs: `file://` URIs collapse to
/// bare absolute paths (the form the create-time resolution and the
/// duplicate check compare), with redundant leading slashes removed
/// (`file:////var/x` would otherwise store the POSIX
/// implementation-defined `//var/x`). Genuinely remote URLs pass
/// through unchanged.
pub(crate) fn normalize_source_url(source_url: &str) -> String {
    let stripped = source_url.strip_prefix("file://").unwrap_or(source_url);
    if let Some(rest) = stripped.strip_prefix('/') {
        format!("/{}", rest.trim_start_matches('/'))
    } else {
        stripped.to_string()
    }
}

/// Normalize an architecture/boot-version token to the canonical lowercase
/// execution-architecture form used by placement and boot artifact stores.
pub(crate) fn normalize_architecture_token(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

pub async fn import_image(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let name = payload
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing name".into()))?;

    let source_url = normalize_source_url(
        payload
            .get("source_url")
            .and_then(|v| v.as_str())
            // "url" alias: chvctl sends both keys (older builds sent only
            // "url", which was silently dropped — kubedoio/chv#339).
            .or_else(|| payload.get("url").and_then(|v| v.as_str()))
            .unwrap_or(""),
    );

    let format = payload
        .get("format")
        .and_then(|v| v.as_str())
        .unwrap_or("qcow2");

    let os = payload.get("os").and_then(|v| v.as_str()).unwrap_or("");

    let architecture = normalize_architecture_token(
        payload
            .get("architecture")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
    );

    let checksum = payload.get("checksum").and_then(|v| v.as_str());

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;

    // Check for duplicate by source_url — on the canonical form, so
    // `file:///x.img` and `/x.img` (the same physical file) cannot
    // import as two rows whose name collision then resolves silently.
    if !source_url.is_empty() {
        let existing: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM images WHERE source_url = ?")
            .bind(&source_url)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| BffError::Internal(format!("failed to check existing image: {}", e)))?;

        if existing > 0 {
            return Err(BffError::Conflict(
                "An image with this source URL already exists".into(),
            ));
        }
    }

    let image_id = chv_common::gen_resource_id();

    sqlx::query(
        r#"INSERT INTO images
           (image_id, display_name, image_type, format, size_bytes, checksum, source_url, os, version, status, node_id, created_at, updated_at)
           VALUES (?, ?, 'disk', ?, NULL, ?, ?, ?, ?, 'available', NULL, datetime('now'), datetime('now'))"#,
    )
    .bind(&image_id)
    .bind(name)
    .bind(format)
    .bind(checksum)
    .bind(&source_url)
    .bind(os)
    .bind(architecture)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert image: {}", e)))?;
    ticket.set_resource(Some("image"), Some(&image_id));
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "image_id": image_id,
        "name": name,
        "source_url": source_url,
        "format": format,
        "status": "available",
    })))
}

pub async fn delete_image(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let image_id = payload
        .get("image_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing image_id".into()))?;

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;

    // Check if image exists
    let exists: bool = sqlx::query_scalar(
        "SELECT COUNT(*) > 0 FROM images WHERE image_id = ? AND status != 'deleted'",
    )
    .bind(image_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("db error: {}", e)))?;

    if !exists {
        return Err(BffError::NotFound(format!("image {} not found", image_id)));
    }

    // Check usage_count
    let usage: i64 = sqlx::query_scalar("SELECT usage_count FROM images WHERE image_id = ?")
        .bind(image_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("db error: {}", e)))?;

    // Soft delete
    sqlx::query("UPDATE images SET status = 'deleted', updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE image_id = ?")
        .bind(image_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to delete image: {}", e)))?;
    ticket.set_resource(Some("image"), Some(image_id));
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "deleted": true,
        "image_id": image_id,
        "was_in_use": usage > 0,
        "usage_count": usage,
    })))
}

fn boot_artifact_store(state: &AppState) -> BootArtifactStore {
    boot_artifact_store_for_runtime_dir(&state.agent_runtime_dir)
}

fn boot_prep_error(status: u16, code: &str, message: impl Into<String>) -> BffError {
    BffError::ClusterApi {
        status,
        code: code.to_string(),
        message: message.into(),
    }
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn create_private_tempdir() -> Result<TempDirGuard, BffError> {
    use std::os::unix::fs::DirBuilderExt;
    let path =
        std::env::temp_dir().join(format!("chv-boot-prep-{}", chv_common::gen_resource_id()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .map_err(|e| BffError::Internal(format!("failed to create boot prep temp dir: {e}")))?;
    Ok(TempDirGuard(path))
}

const MAX_SOURCE_IMAGE_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Normalize a recorded image checksum to the canonical `sha256:<64 hex>`
/// form. Both the prefixed form and a bare 64-character lowercase hex digest
/// are accepted; any other encoding is refused so it cannot be silently
/// ignored during boot preparation.
pub(crate) fn normalize_image_checksum(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    let hex_part = trimmed.strip_prefix("sha256:").unwrap_or(trimmed);
    if hex_part.len() != 64
        || !hex_part
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    {
        return Err("checksum must use sha256:<64 lowercase hex>".to_string());
    }
    Ok(format!("sha256:{hex_part}"))
}

/// Copy the source image into the private preparation directory while hashing
/// the same bytes. Guestfish later inspects this private copy, so a path race
/// between hashing and inspection cannot substitute different bytes.
fn copy_source_image_blocking(
    source_path: &Path,
    dest_path: &Path,
    expected_checksum: Option<&str>,
) -> Result<String, BffError> {
    use sha2::{Digest, Sha256};
    use std::io::{Read as _, Write as _};
    use std::os::unix::fs::OpenOptionsExt as _;

    let expected_digest = match expected_checksum.map(str::trim).filter(|v| !v.is_empty()) {
        Some(raw) => Some(normalize_image_checksum(raw).map_err(|error| {
            boot_prep_error(
                422,
                "BOOT_IMAGE_UNSUPPORTED",
                format!("recorded image checksum is invalid: {error}"),
            )
        })?),
        None => None,
    };
    // O_NOFOLLOW only protects the final path component and a FIFO can block
    // on open; O_NONBLOCK lets the open return so metadata() can reject any
    // non-regular source before a blocking read. O_NONBLOCK is harmless on a
    // regular file on Linux.
    let mut source = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(source_path)
        .map_err(|e| {
            if e.raw_os_error() == Some(libc::ELOOP) {
                boot_prep_error(
                    422,
                    "BOOT_IMAGE_UNSUPPORTED",
                    "source image must not be a symlink",
                )
            } else {
                boot_prep_error(
                    422,
                    "BOOT_IMAGE_UNSUPPORTED",
                    format!("source image is unreadable: {e}"),
                )
            }
        })?;
    let meta = source.metadata().map_err(|e| {
        boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            format!("source image is unreadable: {e}"),
        )
    })?;
    if !meta.file_type().is_file() {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "source image must be a regular file",
        ));
    }
    let len = meta.len();
    if len == 0 {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "source image is empty",
        ));
    }
    if len > MAX_SOURCE_IMAGE_BYTES {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "source image exceeds the bounded 64 GiB preparation limit",
        ));
    }
    let mut dest = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dest_path)
        .map_err(|e| {
            BffError::Internal(format!("failed to create private source image copy: {e}"))
        })?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buf = [0u8; 128 * 1024];
    loop {
        let read = source.read(&mut buf).map_err(|e| {
            boot_prep_error(
                422,
                "BOOT_IMAGE_UNSUPPORTED",
                format!("failed to read source image: {e}"),
            )
        })?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > len || total > MAX_SOURCE_IMAGE_BYTES {
            return Err(boot_prep_error(
                422,
                "BOOT_IMAGE_UNSUPPORTED",
                "source image changed while being copied for preparation",
            ));
        }
        dest.write_all(&buf[..read]).map_err(|e| {
            BffError::Internal(format!("failed to write private source image copy: {e}"))
        })?;
        hasher.update(&buf[..read]);
    }
    if total != len {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "source image changed while being copied for preparation",
        ));
    }
    dest.sync_all().map_err(|e| {
        BffError::Internal(format!("failed to flush private source image copy: {e}"))
    })?;
    let digest = format!("sha256:{}", hex::encode(hasher.finalize()));
    if let Some(expected) = expected_digest {
        if expected != digest {
            return Err(boot_prep_error(
                422,
                "IMAGE_CHECKSUM_MISMATCH",
                "source image bytes do not match the recorded image checksum",
            ));
        }
    }
    Ok(digest)
}

fn validate_image_link_target(target: &str, prefix: &str) -> Result<String, BffError> {
    let target = target.trim();
    if target.is_empty() || !target.starts_with(prefix) || target.chars().any(|c| c.is_control()) {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "image boot link target is not a bounded basename",
        ));
    }
    let release = target.strip_prefix(prefix).ok_or_else(|| {
        boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "image boot link does not use the supported profile",
        )
    })?;
    if release.is_empty()
        || release.starts_with('.')
        || release.contains("..")
        || !release
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
    {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "image boot link target is not a bounded basename",
        ));
    }
    cellhv_core_types::validate_boot_kernel_release(release).map_err(|e| {
        boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            format!("invalid kernel release: {e}"),
        )
    })?;
    Ok(release.to_string())
}

async fn run_guestfish(
    image: &Path,
    format: &str,
    extra_args: &[String],
) -> Result<std::process::Output, BffError> {
    let mut cmd = tokio::process::Command::new("guestfish");
    cmd.arg("--ro");
    if format == "raw" || format == "qcow2" {
        cmd.arg(format!("--format={format}"));
    }
    cmd.arg("-a").arg(image).arg("-i").arg("--no-progress");
    for arg in extra_args {
        cmd.arg(arg);
    }
    cmd.kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(300), cmd.output()).await {
        Err(_) => Err(boot_prep_error(
            503,
            "BOOT_ARTIFACT_UNAVAILABLE",
            "image inspection timed out",
        )),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Err(boot_prep_error(
            503,
            "BOOT_ARTIFACT_UNAVAILABLE",
            "guestfish is not available on this node",
        )),
        Ok(Err(error)) => Err(boot_prep_error(
            503,
            "BOOT_ARTIFACT_UNAVAILABLE",
            format!("image inspection helper failed to start: {error}"),
        )),
        Ok(Ok(output)) => Ok(output),
    }
}

async fn guestfish_readlink(
    image: &Path,
    format: &str,
    guest_path: &str,
) -> Result<String, BffError> {
    let output = run_guestfish(
        image,
        format,
        &["readlink".to_string(), guest_path.to_string()],
    )
    .await?;
    if !output.status.success() {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "image does not expose the supported Linux boot links",
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

async fn guestfish_exists(image: &Path, format: &str, guest_path: &str) -> Result<bool, BffError> {
    let output = run_guestfish(
        image,
        format,
        &["exists".to_string(), guest_path.to_string()],
    )
    .await?;
    if !output.status.success() {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "image inspection could not determine required boot metadata",
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim() == "true")
}

/// Bound guest boot-artifact extraction before `download` runs by inspecting
/// the guest file's metadata (size and regular-file type).
async fn guestfish_regular_file_size(
    image: &Path,
    format: &str,
    guest_path: &str,
) -> Result<u64, BffError> {
    let output = run_guestfish(
        image,
        format,
        &["statns".to_string(), guest_path.to_string()],
    )
    .await?;
    if !output.status.success() {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "image inspection could not determine boot artifact metadata",
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_guestfish_regular_file_size(&stdout)
}

fn parse_guestfish_regular_file_size(stdout: &str) -> Result<u64, BffError> {
    let mut size: Option<u64> = None;
    let mut mode: Option<u64> = None;
    for line in stdout.lines() {
        if let Some(value) = line.strip_prefix("st_size:") {
            size = value.trim().parse::<u64>().ok();
        } else if let Some(value) = line.strip_prefix("st_mode:") {
            mode = value.trim().parse::<u64>().ok();
        }
    }
    let size = size.ok_or_else(|| {
        boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "image inspection returned no boot artifact size",
        )
    })?;
    let mode = mode.ok_or_else(|| {
        boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "image inspection returned no parseable boot artifact mode",
        )
    })?;
    if mode & 0o170000 != 0o100000 {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "image boot artifact must be a regular file",
        ));
    }
    if size == 0 || size > MAX_BOOT_ARTIFACT_BYTES {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "image boot artifact size is outside the bounded preparation limit",
        ));
    }
    Ok(size)
}

fn register_extracted_artifact(
    store: &BootArtifactStore,
    path: &Path,
    media_type: BootArtifactMediaType,
    architecture: &str,
) -> Result<BootArtifactRef, BffError> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            format!("failed to inspect extracted boot artifact: {e}"),
        )
    })?;
    if !meta.file_type().is_file() {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "extracted boot artifact must be a regular file",
        ));
    }
    if meta.len() == 0 {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "extracted boot artifact is empty",
        ));
    }
    if meta.len() > MAX_BOOT_ARTIFACT_BYTES {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "extracted boot artifact exceeds the bounded size limit",
        ));
    }
    store
        .register_artifact_file(path, media_type, architecture)
        .map_err(map_boot_store_error)
}

fn register_prepared_boot_set(
    store: BootArtifactStore,
    kernel_file: String,
    initramfs_file: Option<String>,
    architecture: String,
    kernel_release: String,
    source_image_digest: String,
    temp_dir: PathBuf,
) -> Result<(BootArtifactSetRef, BootArtifactSetManifest), BffError> {
    let kernel_ref = register_extracted_artifact(
        &store,
        &temp_dir.join(&kernel_file),
        BootArtifactMediaType::Kernel,
        &architecture,
    )?;
    let initramfs_ref = match initramfs_file.as_deref() {
        Some(name) => Some(register_extracted_artifact(
            &store,
            &temp_dir.join(name),
            BootArtifactMediaType::Initramfs,
            &architecture,
        )?),
        None => None,
    };
    let manifest = BootArtifactSetManifest {
        version: 1,
        architecture: architecture.clone(),
        kernel_release,
        source_image_digest,
        kernel: kernel_ref,
        initramfs: initramfs_ref,
    };
    manifest.validate().map_err(|e| {
        boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            format!("invalid boot set manifest: {e}"),
        )
    })?;
    let set_ref = store
        .register_manifest(&manifest)
        .map_err(map_boot_store_error)?;
    store
        .resolve_boot_set_for_architecture(&set_ref, &architecture)
        .map_err(map_boot_store_error)?;
    Ok((set_ref, manifest))
}

fn map_boot_store_error(error: cellhv_core_types::ChvError) -> BffError {
    match error {
        cellhv_core_types::ChvError::Precondition { code, reason } => {
            let status = match code.as_str() {
                "BOOT_ARCHITECTURE_MISMATCH" => 422,
                "BOOT_ARTIFACT_SET_MISSING" | "BOOT_ARTIFACT_UNAVAILABLE" => 503,
                _ => 422,
            };
            boot_prep_error(
                status,
                &code,
                format!("boot artifact preparation refused: {reason}"),
            )
        }
        other => boot_prep_error(
            503,
            "BOOT_ARTIFACT_UNAVAILABLE",
            format!("boot artifact preparation refused: {other}"),
        ),
    }
}

#[derive(Debug, sqlx::FromRow)]
struct ImagePrepareRow {
    image_id: String,
    source_url: Option<String>,
    format: Option<String>,
    version: Option<String>,
    checksum: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct ExistingBootSetRow {
    boot_set_digest: String,
    kernel_release: String,
    initramfs_digest: Option<String>,
}

pub async fn prepare_image_boot(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let image_ref = payload
        .get("image_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| BffError::BadRequest("missing image_id".into()))?;
    let requested_arch = payload
        .get("architecture")
        .and_then(|v| v.as_str())
        .map(normalize_architecture_token)
        .filter(|v| !v.is_empty());
    let image = sqlx::query_as::<_, ImagePrepareRow>(
        "SELECT image_id, source_url, format, version, checksum FROM images WHERE image_id = ? AND status != 'deleted'",
    )
    .bind(image_ref)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to look up image: {e}")))?;
    let image = match image {
        Some(row) => row,
        None => sqlx::query_as::<_, ImagePrepareRow>(
            "SELECT image_id, source_url, format, version, checksum FROM images WHERE display_name = ? AND status != 'deleted' ORDER BY created_at DESC, rowid DESC LIMIT 1",
        )
        .bind(image_ref)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up image by name: {e}")))?
        .ok_or_else(|| BffError::NotFound(format!("image {image_ref} not found")))?,
    };
    let source_url = image
        .source_url
        .as_deref()
        .map(normalize_source_url)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            boot_prep_error(
                422,
                "BOOT_IMAGE_UNSUPPORTED",
                "image has no recorded local source path",
            )
        })?;
    if !source_url.starts_with('/') {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "image source must be a local path to prepare boot artifacts",
        ));
    }
    let source_path = PathBuf::from(&source_url);
    let format = image
        .format
        .as_deref()
        .unwrap_or("qcow2")
        .trim()
        .to_ascii_lowercase();
    if format != "raw" && format != "qcow2" {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "image format is not supported by the bounded read-only preparation profile",
        ));
    }
    let current_arch = current_boot_architecture().to_string();
    let image_arch = image
        .version
        .as_deref()
        .map(normalize_architecture_token)
        .filter(|value| !value.is_empty());
    // Both the image-declared and request-declared architecture must match
    // the execution architecture and each other; a request must never be able
    // to override an image recorded for a different architecture.
    for (label, declared) in [
        ("image", image_arch.as_deref()),
        ("requested", requested_arch.as_deref()),
    ] {
        if let Some(declared) = declared {
            if !declared.eq_ignore_ascii_case(&current_arch) {
                return Err(boot_prep_error(
                    422,
                    "BOOT_ARCHITECTURE_MISMATCH",
                    format!(
                        "{label} architecture '{declared}' differs from execution architecture '{current_arch}'"
                    ),
                ));
            }
        }
    }
    if let (Some(image_arch), Some(requested_arch)) =
        (image_arch.as_deref(), requested_arch.as_deref())
    {
        if !image_arch.eq_ignore_ascii_case(requested_arch) {
            return Err(boot_prep_error(
                422,
                "BOOT_ARCHITECTURE_MISMATCH",
                format!(
                    "requested architecture '{requested_arch}' differs from image-declared architecture '{image_arch}'"
                ),
            ));
        }
    }
    // Store only the canonical execution architecture in manifests/DB rows.
    let target_arch = current_arch.clone();

    let temp = create_private_tempdir()?;
    let source_copy = temp.0.join("source-image");
    let source_digest = {
        let source_path = source_path.clone();
        let source_copy = source_copy.clone();
        let checksum = image.checksum.clone();
        tokio::task::spawn_blocking(move || {
            copy_source_image_blocking(&source_path, &source_copy, checksum.as_deref())
        })
        .await
        .map_err(|e| BffError::Internal(format!("image copy task failed: {e}")))??
    };

    let store = boot_artifact_store(&state);
    // Idempotent no-op when this exact source image already has a verified
    // boot set present in the node-local store.
    if let Some(existing) = sqlx::query_as::<_, ExistingBootSetRow>(
        r#"
        SELECT boot_set_digest, kernel_release, initramfs_digest
        FROM image_boot_sets
        WHERE image_id = ? AND lower(trim(architecture)) = ? AND source_image_digest = ?
        ORDER BY created_at DESC, rowid DESC
        LIMIT 1
        "#,
    )
    .bind(&image.image_id)
    .bind(&target_arch)
    .bind(&source_digest)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to look up existing boot set: {e}")))?
    {
        if let Ok(set_ref) = BootArtifactSetRef::new(&existing.boot_set_digest) {
            let store_check = store.clone();
            let arch = target_arch.clone();
            let verified = tokio::task::spawn_blocking(move || {
                store_check.resolve_boot_set_for_architecture(&set_ref, &arch)
            })
            .await
            .map_err(|e| BffError::Internal(format!("boot set verification task failed: {e}")))?;
            if verified.is_ok() {
                let mut tx = state
                    .pool
                    .begin_with("BEGIN IMMEDIATE;")
                    .await
                    .map_err(|e| BffError::Internal(format!("failed to begin transaction: {e}")))?;
                sqlx::query(
                    "UPDATE images SET boot_direct_kernel_capable = 1, \
                     checksum = CASE WHEN checksum IS NULL OR TRIM(checksum) = '' THEN ? ELSE checksum END, \
                     updated_at = datetime('now') WHERE image_id = ?",
                )
                .bind(&source_digest)
                .bind(&image.image_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    BffError::Internal(format!("failed to update image capability: {e}"))
                })?;
                ticket.set_resource(Some("image"), Some(&image.image_id));
                crate::audit::commit_adopted_mutation(tx, ticket.as_ref()).await?;
                state.cache.invalidate("overview").await;
                return Ok(Json(json!({
                    "image_id": image.image_id,
                    "boot_mode": "direct_kernel",
                    "boot_set_digest": existing.boot_set_digest,
                    "kernel_release": existing.kernel_release,
                    "architecture": target_arch,
                    "initramfs_present": existing.initramfs_digest.is_some(),
                    "created": false,
                })));
            }
        }
    }

    let kernel_target = guestfish_readlink(&source_copy, &format, "/boot/vmlinuz").await?;
    let kernel_release = validate_image_link_target(&kernel_target, "vmlinuz-")?;
    let kernel_guest_path = format!("/boot/{}", kernel_target.trim());
    let _kernel_size =
        guestfish_regular_file_size(&source_copy, &format, &kernel_guest_path).await?;
    let has_initrd = guestfish_exists(&source_copy, &format, "/boot/initrd.img").await?;
    let initrd_target = if has_initrd {
        let target = guestfish_readlink(&source_copy, &format, "/boot/initrd.img").await?;
        let initrd_release = validate_image_link_target(&target, "initrd.img-")?;
        if initrd_release != kernel_release {
            return Err(boot_prep_error(
                422,
                "BOOT_SET_MISMATCH",
                "image initramfs link does not match the selected kernel release",
            ));
        }
        let guest_path = format!("/boot/{}", target.trim());
        let _size = guestfish_regular_file_size(&source_copy, &format, &guest_path).await?;
        Some(target.trim().to_string())
    } else {
        None
    };
    let modules_present = guestfish_exists(
        &source_copy,
        &format,
        &format!("/lib/modules/{kernel_release}"),
    )
    .await?;
    if !modules_present {
        return Err(boot_prep_error(
            422,
            "BOOT_SET_MISMATCH",
            "selected kernel release has no matching /lib/modules tree in the image",
        ));
    }

    let kernel_file = "kernel".to_string();
    let initramfs_file = initrd_target.as_ref().map(|_| "initramfs".to_string());
    let script_path = temp.0.join("commands");
    let mut script = format!(
        "download {} {}\n",
        kernel_guest_path,
        temp.0.join(&kernel_file).display()
    );
    if let (Some(target), Some(name)) = (initrd_target.as_ref(), initramfs_file.as_ref()) {
        script.push_str(&format!(
            "download /boot/{} {}\n",
            target.trim(),
            temp.0.join(name).display()
        ));
    }
    std::fs::write(&script_path, script)
        .map_err(|e| BffError::Internal(format!("failed to write image extraction script: {e}")))?;
    let output = run_guestfish(
        &source_copy,
        &format,
        &["-f".to_string(), script_path.display().to_string()],
    )
    .await?;
    if !output.status.success() {
        return Err(boot_prep_error(
            422,
            "BOOT_IMAGE_UNSUPPORTED",
            "read-only image extraction failed",
        ));
    }

    let store_for_register = store.clone();
    let temp_dir = temp.0.clone();
    let arch = target_arch.clone();
    let release = kernel_release.clone();
    let source_digest_for_register = source_digest.clone();
    let (set_ref, manifest) = tokio::task::spawn_blocking(move || {
        register_prepared_boot_set(
            store_for_register,
            kernel_file,
            initramfs_file,
            arch,
            release,
            source_digest_for_register,
            temp_dir,
        )
    })
    .await
    .map_err(|e| BffError::Internal(format!("boot set registration task failed: {e}")))??;
    drop(temp);

    let kernel_ref = manifest.kernel;
    let initramfs_digest = manifest.initramfs.map(|artifact| artifact.digest);

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {e}")))?;
    let inserted = sqlx::query(
        r#"
        INSERT OR IGNORE INTO image_boot_sets
            (image_id, boot_set_digest, architecture, kernel_release,
             source_image_digest, kernel_digest, initramfs_digest, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&image.image_id)
    .bind(&set_ref.digest)
    .bind(&target_arch)
    .bind(&kernel_release)
    .bind(&source_digest)
    .bind(&kernel_ref.digest)
    .bind(&initramfs_digest)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to store image boot set: {e}")))?;
    sqlx::query(
        "UPDATE images SET boot_direct_kernel_capable = 1, \
         checksum = CASE WHEN checksum IS NULL OR TRIM(checksum) = '' THEN ? ELSE checksum END, \
         updated_at = datetime('now') WHERE image_id = ?",
    )
    .bind(&source_digest)
    .bind(&image.image_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to update image capability: {e}")))?;
    ticket.set_resource(Some("image"), Some(&image.image_id));
    crate::audit::commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "image_id": image.image_id,
        "boot_mode": "direct_kernel",
        "boot_set_digest": set_ref.digest,
        "kernel_release": kernel_release,
        "architecture": target_arch,
        "initramfs_present": initrd_target.is_some(),
        "created": inserted.rows_affected() > 0,
    })))
}

#[derive(sqlx::FromRow)]
struct ImageRow {
    image_id: String,
    name: String,
    size: String,
    status: String,
    os: String,
    version: String,
    usage_count: i64,
    last_updated: String,
    boot_firmware_capable: i64,
    boot_direct_kernel_capable: i64,
}

#[cfg(test)]
mod tests {
    use super::{
        normalize_image_checksum, parse_guestfish_regular_file_size, validate_image_link_target,
        BffError,
    };

    fn expect_image_unsupported(err: BffError, context: &str) {
        match err {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!(status, 422, "{context}: {code}");
                assert_eq!(code, "BOOT_IMAGE_UNSUPPORTED", "{context}");
            }
            other => panic!("{context}: expected ClusterApi error, got {other:?}"),
        }
    }

    #[test]
    fn image_link_targets_require_strict_bounded_basenames() {
        assert_eq!(
            validate_image_link_target("vmlinuz-6.8.0-147-generic", "vmlinuz-").unwrap(),
            "6.8.0-147-generic"
        );
        for bad in [
            "",
            "vmlinuz-",
            "vmlinuz-.hidden",
            "vmlinuz-a..b",
            "vmlinuz-6.8.0 generic",
            "vmlinuz-6.8.0\"quoted",
            "vmlinuz-6.8.0/../escape",
            "vmlinuz-6.8.0\nvmlinuz",
            "initrd.img-6.8.0",
        ] {
            assert!(
                validate_image_link_target(bad, "vmlinuz-").is_err(),
                "target {bad:?} must be refused"
            );
        }
    }

    #[test]
    fn recorded_checksum_normalization_is_strict() {
        let hex = "a".repeat(64);
        assert_eq!(
            normalize_image_checksum(&hex).unwrap(),
            format!("sha256:{hex}")
        );
        assert_eq!(
            normalize_image_checksum(&format!("sha256:{hex}")).unwrap(),
            format!("sha256:{hex}")
        );
        for bad in [
            "",
            "sha256:abc",
            &"A".repeat(64),
            &format!("md5:{}", "a".repeat(64)),
            &format!("sha256:{}", "g".repeat(64)),
        ] {
            assert!(
                normalize_image_checksum(bad).is_err(),
                "checksum {bad:?} must be refused"
            );
        }
    }

    #[test]
    fn guestfish_stat_requires_parseable_regular_file_mode() {
        assert_eq!(
            parse_guestfish_regular_file_size("st_size: 123\nst_mode: 33188\n").unwrap(),
            123
        );
        for stdout in [
            "st_size: 123\n",
            "st_size: 123\nst_mode: not-a-number\n",
            "st_size: 123\nst_mode: 16877\n",
            "st_mode: 33188\n",
        ] {
            let err = parse_guestfish_regular_file_size(stdout).unwrap_err();
            expect_image_unsupported(err, stdout);
        }
    }

    #[test]
    fn source_copy_refuses_fifo_without_blocking() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let temp = tempfile::tempdir().unwrap();
        let fifo = temp.path().join("source.fifo");
        let c_path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: c_path is a valid NUL-terminated filesystem path.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());

        let dest = temp.path().join("copy");
        let err = super::copy_source_image_blocking(&fifo, &dest, None).unwrap_err();
        expect_image_unsupported(err, "fifo source");
        assert!(
            !dest.exists(),
            "no private copy should be created for a FIFO"
        );
    }
}
