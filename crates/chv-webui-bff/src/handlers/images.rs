use axum::{
    extract::{Multipart, State},
    http::HeaderMap,
    response::Json,
};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use cellhv_core_types::{
    BootArtifactMediaType, BootArtifactRef, BootArtifactSetManifest, BootArtifactSetRef,
};
use chv_boot_artifacts::{
    boot_artifact_store_for_runtime_dir, current_boot_architecture, BootArtifactStore,
    MAX_BOOT_ARTIFACT_BYTES,
};

use crate::audit::{commit_adopted_mutation, AuditOutboxTicket, AuditTicket};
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
    let total_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM images WHERE status != 'deleted' AND image_type != 'iso_media'",
    )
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
            boot_direct_kernel_capable,
            node_id,
            checksum,
            source_url,
            format,
            size_bytes
        FROM images
        WHERE status != 'deleted' AND image_type != 'iso_media'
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
                "node_id": r.node_id,
                "checksum": r.checksum,
                "source_url": r.source_url,
                "format": r.format,
                "size_bytes": r.size_bytes,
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

type ImageDeleteSnapshotRow = (Option<String>, Option<String>, Option<String>, i64, String);

fn image_reference_candidates(
    image_id: &str,
    source_url: Option<&str>,
    display_name: Option<&str>,
) -> Vec<String> {
    let mut candidates = Vec::new();
    let mut push_unique = |value: &str| {
        let trimmed = value.trim();
        if !trimmed.is_empty() && !candidates.iter().any(|existing| existing == trimmed) {
            candidates.push(trimmed.to_string());
        }
    };
    push_unique(image_id);
    if let Some(source_url) = source_url {
        push_unique(source_url);
        if source_url.trim().starts_with('/') {
            push_unique(&format!("file://{}", source_url.trim()));
        }
    }
    if let Some(display_name) = display_name {
        push_unique(display_name);
    }
    candidates
}

async fn count_image_references_on(
    conn: &mut sqlx::SqliteConnection,
    image_id: &str,
    source_url: Option<&str>,
    display_name: Option<&str>,
) -> Result<(i64, i64, i64), sqlx::Error> {
    // Bind only non-empty candidates and require the stored reference itself
    // to be non-empty. Binding `""`/NULL placeholders with COALESCE(...) would
    // otherwise make rows with NULL/empty references match every image and
    // produce a false IMAGE_IN_USE.
    let candidates = image_reference_candidates(image_id, source_url, display_name);
    let mut vds_query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT COUNT(*) FROM vm_desired_state \
         WHERE image_ref IS NOT NULL AND image_ref != '' AND image_ref IN (",
    );
    {
        let mut separated = vds_query.separated(", ");
        for candidate in &candidates {
            separated.push_bind(candidate.as_str());
        }
    }
    vds_query.push(") AND lower(COALESCE(desired_status, '')) NOT IN ('deleted', 'deleting')");
    let vds_refs: i64 = vds_query.build_query_scalar().fetch_one(&mut *conn).await?;

    let mut template_query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT COUNT(*) FROM vm_templates \
         WHERE image_id IS NOT NULL AND image_id != '' AND image_id IN (",
    );
    {
        let mut separated = template_query.separated(", ");
        for candidate in &candidates {
            separated.push_bind(candidate.as_str());
        }
    }
    template_query.push(")");
    let template_refs: i64 = template_query
        .build_query_scalar()
        .fetch_one(&mut *conn)
        .await?;

    let boot_set_refs: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM image_boot_sets WHERE image_id = ?")
            .bind(image_id)
            .fetch_one(&mut *conn)
            .await?;
    Ok((vds_refs, template_refs, boot_set_refs))
}

fn image_in_use_error(
    image_id: &str,
    usage: i64,
    vds_refs: i64,
    template_refs: i64,
    boot_set_refs: i64,
) -> BffError {
    BffError::ClusterApi {
        status: 409,
        code: "IMAGE_IN_USE".to_string(),
        message: format!(
            "image {image_id} is still referenced (usage_count={usage}, vm_desired_state={vds_refs}, vm_templates={template_refs}, image_boot_sets={boot_set_refs}); delete or retarget those references first"
        ),
    }
}

const MAX_IMAGE_IDEMPOTENCY_KEY_BYTES: usize = 128;
const IMAGE_UPLOAD_IDEMPOTENCY_PREFIX: &str = "image-upload:";
const IMAGE_DELETE_IDEMPOTENCY_PREFIX: &str = "image-delete:";

fn validate_image_idempotency_key(raw: &str) -> Result<String, BffError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_IMAGE_IDEMPOTENCY_KEY_BYTES
        || trimmed == "."
        || trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(BffError::BadRequest(format!(
            "idempotency key must be 1-{MAX_IMAGE_IDEMPOTENCY_KEY_BYTES} ASCII characters using letters, digits, '.', '_' or '-'"
        )));
    }
    Ok(trimmed.to_string())
}

fn idempotency_header_key(headers: &HeaderMap) -> Result<Option<String>, BffError> {
    let Some(value) = headers.get("idempotency-key") else {
        return Ok(None);
    };
    let raw = value
        .to_str()
        .map_err(|_| BffError::BadRequest("Idempotency-Key header must be ASCII".to_string()))?;
    if raw.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(raw.to_string()))
}

fn resolve_image_idempotency_key(
    header: Option<String>,
    field: Option<String>,
) -> Result<Option<String>, BffError> {
    let header = header
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let field = field
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let raw = match (header, field) {
        (Some(header), Some(field)) if header != field => {
            return Err(BffError::BadRequest(
                "Idempotency-Key header and idempotency_key field disagree".to_string(),
            ))
        }
        (Some(value), _) | (_, Some(value)) => value,
        (None, None) => return Ok(None),
    };
    validate_image_idempotency_key(&raw).map(Some)
}

fn image_idempotency_conflict(message: impl Into<String>) -> BffError {
    BffError::ClusterApi {
        status: 409,
        code: "IDEMPOTENCY_CONFLICT".to_string(),
        message: message.into(),
    }
}

fn image_idempotency_in_progress(key: &str, operation_id: &str) -> BffError {
    BffError::ClusterApi {
        status: 409,
        code: "IDEMPOTENCY_IN_PROGRESS".to_string(),
        message: format!(
            "an image operation with idempotency key '{key}' is already in progress (operation {operation_id})"
        ),
    }
}

#[derive(sqlx::FromRow)]
struct ImageOperationRow {
    operation_id: String,
    resource_id: Option<String>,
    correlation_id: Option<String>,
    status: String,
    operation_type: String,
    requested_by: Option<String>,
}

async fn find_image_operation(
    conn: &mut sqlx::SqliteConnection,
    idempotency_key: &str,
) -> Result<Option<ImageOperationRow>, BffError> {
    sqlx::query_as::<_, ImageOperationRow>(
        "SELECT operation_id, resource_id, correlation_id, status, operation_type, requested_by \
             FROM operations WHERE idempotency_key = ?",
    )
    .bind(idempotency_key)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|error| {
        BffError::Internal(format!("failed to look up image idempotency key: {error}"))
    })
}

fn image_upload_request_fingerprint(meta: &ImageUploadMeta) -> String {
    use sha2::{Digest, Sha256};
    fn push_field(hasher: &mut Sha256, value: &str) {
        hasher.update((value.len() as u64).to_be_bytes());
        hasher.update(value.as_bytes());
    }
    let mut hasher = Sha256::new();
    push_field(&mut hasher, "image-upload-v1");
    push_field(&mut hasher, &meta.name);
    push_field(&mut hasher, &meta.node_id);
    push_field(&mut hasher, &meta.expected_size_bytes.to_string());
    push_field(&mut hasher, &meta.format);
    push_field(&mut hasher, meta.expected_sha256.as_deref().unwrap_or(""));
    push_field(&mut hasher, &meta.os);
    push_field(&mut hasher, &meta.architecture);
    format!("sha256:{}", hex::encode(hasher.finalize()))
}

async fn replay_image_upload_operation(
    state: &AppState,
    record: &ImageOperationRow,
    fingerprint: &str,
    idempotency_key: &str,
) -> Result<Json<Value>, BffError> {
    if record.operation_type != "ImageUpload" {
        return Err(image_idempotency_conflict(format!(
            "idempotency key '{idempotency_key}' belongs to a different operation type '{}'",
            record.operation_type
        )));
    }
    if record.correlation_id.as_deref() != Some(fingerprint) {
        return Err(image_idempotency_conflict(format!(
            "idempotency key '{idempotency_key}' was already used for a different image upload request (operation {})",
            record.operation_id
        )));
    }
    if record.status == "Running" {
        return Err(image_idempotency_in_progress(
            idempotency_key,
            &record.operation_id,
        ));
    }
    if record.status != "Succeeded" {
        return Err(image_idempotency_conflict(format!(
            "idempotency key '{idempotency_key}' recorded a failed upload (operation {}, status {}); use a new idempotency key",
            record.operation_id, record.status
        )));
    }
    let image_id = record
        .resource_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            image_idempotency_conflict(format!(
                "idempotency key '{idempotency_key}' recorded upload {} without an image id",
                record.operation_id
            ))
        })?;
    #[derive(sqlx::FromRow)]
    struct ReplayedImageMetadata {
        display_name: String,
        node_id: Option<String>,
        size_bytes: Option<i64>,
        checksum: Option<String>,
        source_url: Option<String>,
        format: Option<String>,
        os: Option<String>,
        version: Option<String>,
        status: String,
    }
    let row = sqlx::query_as::<_, ReplayedImageMetadata>(
        "SELECT display_name, node_id, size_bytes, checksum, source_url, format, os, version, status \
         FROM images WHERE image_id = ? AND status != 'deleted'",
    )
    .bind(image_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| {
        BffError::Internal(format!(
            "failed to load replayed uploaded image metadata: {error}"
        ))
    })?;
    let Some(ReplayedImageMetadata {
        display_name,
        node_id,
        size_bytes,
        checksum,
        source_url,
        format,
        os,
        version,
        status,
    }) = row
    else {
        return Err(image_idempotency_conflict(format!(
            "idempotency key '{idempotency_key}' recorded upload {} for image '{}' which is no longer available",
            record.operation_id, image_id
        )));
    };
    Ok(Json(json!({
        "image_id": image_id,
        "name": display_name,
        "node_id": node_id,
        "format": format.unwrap_or_else(|| "qcow2".to_string()),
        "size_bytes": size_bytes.unwrap_or_default(),
        "checksum": checksum.unwrap_or_default(),
        "source_url": source_url.unwrap_or_default(),
        "status": status,
        "os": os.unwrap_or_default(),
        "architecture": version.unwrap_or_default(),
        "replayed": true,
        "operation_id": record.operation_id,
        "idempotency_key": idempotency_key,
    })))
}

fn validate_image_delete_result(
    result: &crate::mutations::ImageDeleteResult,
    image_id: &str,
    node_id: &str,
) -> Result<(), BffError> {
    if result.image_id != image_id || result.node_id != node_id {
        return Err(BffError::Internal(format!(
            "control plane returned image delete result for ({}, {}) instead of ({}, {})",
            result.image_id, result.node_id, image_id, node_id
        )));
    }
    let path = result.absolute_path.as_str();
    let path_obj = Path::new(path);
    let expected_name = format!("{image_id}.qcow2");
    if !path.starts_with('/')
        || path.contains('\0')
        || path.chars().any(|c| c.is_control())
        || !path_obj.is_absolute()
        || path_obj.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
        || path_obj.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str())
    {
        return Err(BffError::Internal(
            "control plane returned an unsafe image delete runtime path".into(),
        ));
    }
    Ok(())
}

async fn replay_image_delete_operation(
    state: &AppState,
    record: &ImageOperationRow,
    image_id: &str,
    idempotency_key: &str,
) -> Result<Json<Value>, BffError> {
    if record.operation_type != "ImageDelete" {
        return Err(image_idempotency_conflict(format!(
            "idempotency key '{idempotency_key}' belongs to a different operation type '{}'",
            record.operation_type
        )));
    }
    if record.resource_id.as_deref() != Some(image_id)
        || record.correlation_id.as_deref() != Some(image_id)
    {
        return Err(image_idempotency_conflict(format!(
            "idempotency key '{idempotency_key}' was already used for a different image delete request (operation {})",
            record.operation_id
        )));
    }
    if record.status == "Running" {
        return Err(image_idempotency_in_progress(
            idempotency_key,
            &record.operation_id,
        ));
    }
    if record.status != "Succeeded" {
        return Err(image_idempotency_conflict(format!(
            "idempotency key '{idempotency_key}' recorded a failed image delete (operation {}, status {}); use a new idempotency key",
            record.operation_id, record.status
        )));
    }
    let row: Option<(Option<String>, i64)> =
        sqlx::query_as("SELECT node_id, usage_count FROM images WHERE image_id = ?")
            .bind(image_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(|error| {
                BffError::Internal(format!(
                    "failed to load replayed deleted image metadata: {error}"
                ))
            })?;
    let Some((node_id, usage)) = row else {
        return Err(image_idempotency_conflict(format!(
            "idempotency key '{idempotency_key}' recorded delete {} for missing image '{}'",
            record.operation_id, image_id
        )));
    };
    let uploaded_node_id = node_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let (artifact_deleted, artifact_existed, artifact_replayed, artifact_path) =
        match uploaded_node_id.as_deref() {
            Some(node_id) => {
                if !chv_common::is_safe_id(node_id) {
                    return Err(BffError::Internal(format!(
                        "image {image_id} row carries an unsafe node_id"
                    )));
                }
                let requested_by = record
                    .requested_by
                    .clone()
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "system".to_string());
                let result = state
                    .mutations
                    .delete_image(
                        crate::mutations::ImageDeleteSpec {
                            image_id: image_id.to_string(),
                            operation_id: record.operation_id.clone(),
                            node_id: node_id.to_string(),
                            requested_by,
                        },
                        None,
                    )
                    .await?;
                validate_image_delete_result(&result, image_id, node_id)?;
                (
                    result.deleted,
                    result.existed,
                    true,
                    Some(result.absolute_path),
                )
            }
            None => (false, false, false, None),
        };
    Ok(Json(json!({
        "deleted": true,
        "image_id": image_id,
        "was_in_use": false,
        "usage_count": usage,
        "node_id": uploaded_node_id,
        "metadata_only": uploaded_node_id.is_none(),
        "artifact_deleted": artifact_deleted,
        "artifact_existed": artifact_existed,
        "artifact_replayed": artifact_replayed,
        "artifact_path": artifact_path,
        "operation_id": record.operation_id,
        "replayed": true,
        "idempotency_key": idempotency_key,
    })))
}

const IMAGE_DELETE_RECOVERY_LEASE_MS: i64 = 60_000;
const IMAGE_DELETE_RECOVERY_BATCH_LIMIT: i64 = 32;
const IMAGE_RECOVERY_TERMINAL_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const IMAGE_RECOVERY_PRUNE_BATCH_LIMIT: i64 = 128;

/// #1208: ownership token for a durable image recovery row. Every phase
/// transition, rollback, completion, and retry-error release names the exact
/// `(lease_owner, lease_generation)` acquired by this actor, so a stale or
/// concurrent worker can never modify another worker's row.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ImageRecoveryLease {
    owner: String,
    generation: i64,
}

impl ImageRecoveryLease {
    fn for_new_operation() -> Self {
        Self {
            owner: chv_common::gen_resource_id(),
            generation: 0,
        }
    }
}

/// In-process set of upload operations whose handler/guard still owns a live
/// upload task or has not yet committed metadata or handed cleanup off. Sweeps
/// skip these rows even if a lease timestamp looks expired, so cleanup can
/// never confirm artifact absence while a live upload could still publish.
static ACTIVE_IMAGE_UPLOADS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

struct ActiveUploadRegistration {
    operation_id: String,
}

impl ActiveUploadRegistration {
    fn register(operation_id: &str) -> Self {
        ACTIVE_IMAGE_UPLOADS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(operation_id.to_string());
        Self {
            operation_id: operation_id.to_string(),
        }
    }
}

impl Drop for ActiveUploadRegistration {
    fn drop(&mut self) {
        ACTIVE_IMAGE_UPLOADS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.operation_id);
    }
}

fn upload_operation_is_active(operation_id: &str) -> bool {
    ACTIVE_IMAGE_UPLOADS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(operation_id)
}

/// In-process set of delete operations whose HTTP handler still owns the
/// recovery row. Startup/periodic recovery must never steal or roll back a
/// live request even if a test or misordered boot invokes recovery concurrently.
static ACTIVE_IMAGE_DELETES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

struct ActiveDeleteRegistration {
    operation_id: String,
}

impl ActiveDeleteRegistration {
    fn register(operation_id: &str) -> Self {
        ACTIVE_IMAGE_DELETES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(operation_id.to_string());
        Self {
            operation_id: operation_id.to_string(),
        }
    }
}

impl Drop for ActiveDeleteRegistration {
    fn drop(&mut self) {
        ACTIVE_IMAGE_DELETES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.operation_id);
    }
}

fn delete_operation_is_active(operation_id: &str) -> bool {
    ACTIVE_IMAGE_DELETES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(operation_id)
}

async fn ensure_sqlite_column(
    pool: &sqlx::SqlitePool,
    table: &str,
    column: &str,
    column_ddl: &str,
) -> Result<(), BffError> {
    let exists: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?"
    )))
    .bind(column)
    .fetch_one(pool)
    .await
    .map_err(|error| {
        BffError::Internal(format!(
            "failed to inspect recovery table {table}.{column}: {error}"
        ))
    })?;
    if exists == 0 {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE {table} ADD COLUMN {column_ddl}"
        )))
        .execute(pool)
        .await
        .map_err(|error| {
            BffError::Internal(format!(
                "failed to add recovery column {table}.{column}: {error}"
            ))
        })?;
    }
    Ok(())
}

async fn ensure_image_delete_recovery_schema(pool: &sqlx::SqlitePool) -> Result<(), BffError> {
    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS image_delete_recovery (
            operation_id TEXT PRIMARY KEY,
            idempotency_store_key TEXT,
            image_id TEXT NOT NULL,
            node_id TEXT,
            source_url TEXT,
            display_name TEXT,
            requested_by TEXT NOT NULL,
            previous_status TEXT NOT NULL,
            phase TEXT NOT NULL CHECK (phase IN (
                'claimed', 'dispatched', 'finalize_pending', 'needs_attention', 'completed'
            )),
            artifact_deleted INTEGER,
            artifact_existed INTEGER,
            artifact_replayed INTEGER,
            artifact_path TEXT,
            last_error TEXT,
            lease_unix_ms INTEGER NOT NULL,
            lease_owner TEXT,
            lease_generation INTEGER NOT NULL DEFAULT 0,
            created_unix_ms INTEGER NOT NULL,
            updated_unix_ms INTEGER NOT NULL
        )
        "#,
    )
    .execute(pool)
    .await
    .map_err(|error| {
        BffError::Internal(format!(
            "failed to initialize image delete recovery table: {error}"
        ))
    })?;
    ensure_sqlite_column(
        pool,
        "image_delete_recovery",
        "lease_owner",
        "lease_owner TEXT",
    )
    .await?;
    ensure_sqlite_column(
        pool,
        "image_delete_recovery",
        "lease_generation",
        "lease_generation INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS image_delete_recovery_phase_lease_idx \
         ON image_delete_recovery (phase, lease_unix_ms)",
    )
    .execute(pool)
    .await
    .map_err(|error| {
        BffError::Internal(format!(
            "failed to initialize image delete recovery index: {error}"
        ))
    })?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS image_delete_recovery_phase_updated_idx \
         ON image_delete_recovery (phase, updated_unix_ms)",
    )
    .execute(pool)
    .await
    .map_err(|error| {
        BffError::Internal(format!(
            "failed to initialize image delete recovery retention index: {error}"
        ))
    })?;
    Ok(())
}

fn bounded_recovery_error(error: &BffError) -> String {
    let text = format!("{error:?}");
    text.chars().take(512).collect()
}

fn is_local_backend_delete_refusal(error: &BffError) -> bool {
    matches!(
        error,
        BffError::ClusterApi {
            status: 422,
            code,
            message: _,
        } if code == "IMAGE_LOCAL_BACKEND_REQUIRED"
    )
}

fn definitive_pre_side_effect_delete_failure(error: &BffError) -> bool {
    match error {
        BffError::BadRequest(_) => true,
        BffError::ClusterApi {
            status,
            code,
            message: _,
        } => {
            *status == 400
                || (*status == 501 && code == "FEATURE_UNAVAILABLE")
                // #1208: agent/stord refuse non-local backends before any
                // delete claim or filesystem side effect.
                || (*status == 422 && code == "IMAGE_LOCAL_BACKEND_REQUIRED")
        }
        _ => false,
    }
}

/// #1208: typed upload refusals that prove no artifact or temp could have been
/// published by this upload attempt. Both are refused before the upload stream
/// reaches stord:
/// - `501 FEATURE_UNAVAILABLE`: old agent without `ImageService` (gRPC
///   UNIMPLEMENTED) or an unsupported control-plane/BFF mutation adapter;
/// - `422 IMAGE_LOCAL_BACKEND_REQUIRED`: agent preflight before connecting to
///   stord (and stord's own first-line local-backend check).
///
/// Every other upload failure remains fail-closed: it may have crossed the
/// publish boundary, so cleanup must still attempt the idempotent delete and
/// retain `cleanup_pending`/the reservation when absence is unconfirmed.
fn definitive_pre_publication_upload_refusal(error: &BffError) -> bool {
    match error {
        BffError::ClusterApi {
            status,
            code,
            message: _,
        } => {
            (*status == 501 && code == "FEATURE_UNAVAILABLE")
                || (*status == 422 && code == "IMAGE_LOCAL_BACKEND_REQUIRED")
        }
        _ => false,
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct ImageDeleteRecoveryRow {
    operation_id: String,
    idempotency_store_key: Option<String>,
    image_id: String,
    node_id: Option<String>,
    source_url: Option<String>,
    display_name: Option<String>,
    requested_by: String,
    previous_status: String,
    phase: String,
    artifact_deleted: Option<i64>,
    artifact_existed: Option<i64>,
    artifact_replayed: Option<i64>,
    artifact_path: Option<String>,
}

struct ImageDeleteFinalize<'a> {
    operation_id: &'a str,
    idempotency_store_key: Option<&'a str>,
    image_id: &'a str,
    node_id: Option<&'a str>,
    source_url: Option<&'a str>,
    display_name: Option<&'a str>,
    requested_by: &'a str,
    artifact_deleted: bool,
    artifact_existed: bool,
    artifact_replayed: bool,
    artifact_path: Option<&'a str>,
    lease: &'a ImageRecoveryLease,
}

#[derive(Debug)]
enum FinalizeImageDeleteError {
    Validation(BffError),
    Internal(BffError),
}

/// Atomically roll back a delete claim only while the recovery row is still in
/// the exact phase and owned by this lease. The phase/ownership check runs in
/// the same `BEGIN IMMEDIATE` transaction as restoring image status and
/// removing the idempotency claim, so a stale recovery snapshot can never undo
/// a live request that has already advanced or dispatched.
async fn rollback_image_delete_claim(
    pool: &sqlx::SqlitePool,
    operation_id: &str,
    image_id: &str,
    previous_status: &str,
    had_idempotency_claim: bool,
    expected_phase: &str,
    lease: &ImageRecoveryLease,
) -> Result<bool, BffError> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|error| BffError::Internal(format!("begin cleanup tx: {error}")))?;
    let current: Option<(String, Option<String>, i64)> = sqlx::query_as(
        "SELECT phase, lease_owner, lease_generation FROM image_delete_recovery \
         WHERE operation_id = ?",
    )
    .bind(operation_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| BffError::Internal(format!("read delete recovery claim: {error}")))?;
    let Some((phase, owner, generation)) = current else {
        return Ok(false);
    };
    if phase != expected_phase
        || owner.as_deref() != Some(lease.owner.as_str())
        || generation != lease.generation
    {
        return Ok(false);
    }
    let restored = sqlx::query(
        "UPDATE images SET status = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         WHERE image_id = ? AND status = 'deleting'",
    )
    .bind(previous_status)
    .bind(image_id)
    .execute(&mut *tx)
    .await
    .map_err(|error| BffError::Internal(format!("restore image status: {error}")))?;
    if restored.rows_affected() != 1 {
        return Ok(false);
    }
    if had_idempotency_claim {
        sqlx::query("DELETE FROM operations WHERE operation_id = ? AND status = 'Running'")
            .bind(operation_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| BffError::Internal(format!("remove delete claim: {error}")))?;
    }
    let deleted = sqlx::query(
        "DELETE FROM image_delete_recovery \
         WHERE operation_id = ? AND phase = ? AND lease_owner = ? AND lease_generation = ?",
    )
    .bind(operation_id)
    .bind(expected_phase)
    .bind(&lease.owner)
    .bind(lease.generation)
    .execute(&mut *tx)
    .await
    .map_err(|error| BffError::Internal(format!("remove delete recovery row: {error}")))?;
    if deleted.rows_affected() != 1 {
        return Ok(false);
    }
    tx.commit()
        .await
        .map_err(|error| BffError::Internal(format!("commit cleanup tx: {error}")))?;
    Ok(true)
}

async fn record_image_delete_retry_error(
    pool: &sqlx::SqlitePool,
    operation_id: &str,
    phase: &str,
    lease: &ImageRecoveryLease,
    error: &BffError,
) {
    let now = chv_common::now_unix_ms();
    if let Err(db_error) = sqlx::query(
        "UPDATE image_delete_recovery \
         SET last_error = ?, lease_unix_ms = ?, updated_unix_ms = ? \
         WHERE operation_id = ? AND phase = ? AND lease_owner = ? AND lease_generation = ? \
           AND phase NOT IN ('needs_attention', 'completed')",
    )
    .bind(bounded_recovery_error(error))
    .bind(now)
    .bind(now)
    .bind(operation_id)
    .bind(phase)
    .bind(&lease.owner)
    .bind(lease.generation)
    .execute(pool)
    .await
    {
        tracing::warn!(
            %operation_id,
            error = %db_error,
            "failed to record image delete retryable recovery error"
        );
    }
}

async fn mark_image_delete_needs_attention(
    pool: &sqlx::SqlitePool,
    operation_id: &str,
    lease: &ImageRecoveryLease,
    error: &BffError,
) -> Result<(), BffError> {
    let now = chv_common::now_unix_ms();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|db_error| {
            BffError::Internal(format!("begin delete needs-attention tx: {db_error}"))
        })?;
    let updated = sqlx::query(
        "UPDATE image_delete_recovery \
         SET phase = 'needs_attention', last_error = ?, lease_unix_ms = 0, updated_unix_ms = ? \
         WHERE operation_id = ? AND lease_owner = ? AND lease_generation = ? \
           AND phase NOT IN ('needs_attention', 'completed')",
    )
    .bind(bounded_recovery_error(error))
    .bind(now)
    .bind(operation_id)
    .bind(&lease.owner)
    .bind(lease.generation)
    .execute(&mut *tx)
    .await
    .map_err(|db_error| {
        BffError::Internal(format!("record delete needs-attention phase: {db_error}"))
    })?;
    if updated.rows_affected() == 0 {
        return Ok(());
    }
    sqlx::query(
        "UPDATE operations \
         SET status = 'Failed', error_code = 'IMAGE_DELETE_NEEDS_ATTENTION', error_message = ?, \
             completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         WHERE operation_id = ? AND status = 'Running'",
    )
    .bind(bounded_recovery_error(error))
    .bind(operation_id)
    .execute(&mut *tx)
    .await
    .map_err(|db_error| {
        BffError::Internal(format!("record delete operation failure: {db_error}"))
    })?;
    tx.commit().await.map_err(|db_error| {
        BffError::Internal(format!("commit delete needs-attention tx: {db_error}"))
    })
}

fn recovered_image_delete_audit_ticket(finalize: &ImageDeleteFinalize<'_>) -> AuditOutboxTicket {
    let requested_by = finalize.requested_by.trim();
    let subject = if requested_by.is_empty() {
        "system".to_string()
    } else {
        requested_by.to_string()
    };
    AuditOutboxTicket::from_payload(chv_controlplane_store::AuditLogInsert {
        occurred_at_ms: chv_common::now_unix_ms(),
        actor_id: "system:image-delete-recovery".to_string(),
        actor_username: subject.clone(),
        actor_role: "system".to_string(),
        action: "image.delete".to_string(),
        method: "POST".to_string(),
        path: "/v1/images/delete".to_string(),
        resource_kind: Some("image".to_string()),
        resource_id: Some(finalize.image_id.to_string()),
        outcome: chv_controlplane_store::AUDIT_OUTCOME_SUCCESS.to_string(),
        status_code: 200,
        correlation_id: None,
        operation_id: Some(finalize.operation_id.to_string()),
        source_ip: None,
        metadata: json!({
            "auth_source": "system_recovery",
            "requested_by": subject,
        })
        .to_string(),
    })
}

async fn finalize_image_delete_metadata(
    pool: &sqlx::SqlitePool,
    ticket: Option<&AuditTicket>,
    recovered: bool,
    finalize: &ImageDeleteFinalize<'_>,
) -> Result<i64, FinalizeImageDeleteError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE;").await.map_err(|e| {
        FinalizeImageDeleteError::Internal(BffError::Internal(format!(
            "failed to begin transaction: {e}"
        )))
    })?;
    let row: Option<ImageDeleteSnapshotRow> = sqlx::query_as(
        "SELECT node_id, source_url, display_name, usage_count, status FROM images \
         WHERE image_id = ?",
    )
    .bind(finalize.image_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        FinalizeImageDeleteError::Internal(BffError::Internal(format!("db error: {e}")))
    })?;
    let Some((
        current_node_id,
        current_source_url,
        current_display_name,
        current_usage,
        current_status,
    )) = row
    else {
        return Err(FinalizeImageDeleteError::Validation(BffError::NotFound(
            format!("image {} not found", finalize.image_id),
        )));
    };
    let current_uploaded_node = current_node_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if current_status != "deleting"
        || current_uploaded_node != finalize.node_id
        || current_source_url.as_deref() != finalize.source_url
        || current_display_name.as_deref() != finalize.display_name
    {
        return Err(FinalizeImageDeleteError::Validation(BffError::Conflict(
            format!(
                "image {} changed while its artifact delete was in flight",
                finalize.image_id
            ),
        )));
    }
    let (vds_refs, template_refs, boot_set_refs) = count_image_references_on(
        &mut tx,
        finalize.image_id,
        finalize.source_url,
        finalize.display_name,
    )
    .await
    .map_err(|e| {
        FinalizeImageDeleteError::Internal(BffError::Internal(format!("db error: {e}")))
    })?;
    if current_usage > 0 || vds_refs > 0 || template_refs > 0 || boot_set_refs > 0 {
        return Err(FinalizeImageDeleteError::Validation(image_in_use_error(
            finalize.image_id,
            current_usage,
            vds_refs,
            template_refs,
            boot_set_refs,
        )));
    }
    sqlx::query(
        "UPDATE images SET status = 'deleted', updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         WHERE image_id = ? AND status = 'deleting'",
    )
    .bind(finalize.image_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| {
        FinalizeImageDeleteError::Internal(BffError::Internal(format!(
            "failed to delete image: {e}"
        )))
    })?;
    if let Some(store_key) = finalize.idempotency_store_key {
        let updated = sqlx::query(
            "UPDATE operations SET status = 'Succeeded', completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             WHERE operation_id = ? AND idempotency_key = ? AND status = 'Running'",
        )
        .bind(finalize.operation_id)
        .bind(store_key)
        .execute(&mut *tx)
        .await
        .map_err(|error| {
            FinalizeImageDeleteError::Internal(BffError::Internal(format!(
                "failed to record image delete idempotency operation: {error}"
            )))
        })?;
        if updated.rows_affected() != 1 {
            return Err(FinalizeImageDeleteError::Internal(BffError::Internal(
                "image delete idempotency claim disappeared before commit".to_string(),
            )));
        }
    }
    let now = chv_common::now_unix_ms();
    let recovery_updated = sqlx::query(
        "UPDATE image_delete_recovery \
         SET phase = 'completed', artifact_deleted = ?, artifact_existed = ?, \
             artifact_replayed = ?, artifact_path = ?, last_error = NULL, \
             lease_unix_ms = 0, lease_owner = NULL, updated_unix_ms = ? \
         WHERE operation_id = ? AND phase = 'finalize_pending' \
           AND lease_owner = ? AND lease_generation = ?",
    )
    .bind(if finalize.artifact_deleted {
        1_i64
    } else {
        0_i64
    })
    .bind(if finalize.artifact_existed {
        1_i64
    } else {
        0_i64
    })
    .bind(if finalize.artifact_replayed {
        1_i64
    } else {
        0_i64
    })
    .bind(finalize.artifact_path)
    .bind(now)
    .bind(finalize.operation_id)
    .bind(&finalize.lease.owner)
    .bind(finalize.lease.generation)
    .execute(&mut *tx)
    .await
    .map_err(|error| {
        FinalizeImageDeleteError::Internal(BffError::Internal(format!(
            "failed to record image delete recovery completion: {error}"
        )))
    })?;
    if recovery_updated.rows_affected() != 1 {
        return Err(FinalizeImageDeleteError::Internal(BffError::Internal(
            "image delete recovery claim disappeared or changed owner before commit".to_string(),
        )));
    }
    if recovered {
        let audit_ticket = recovered_image_delete_audit_ticket(finalize);
        commit_adopted_mutation(tx, Some(&audit_ticket))
            .await
            .map_err(FinalizeImageDeleteError::Internal)?;
    } else {
        commit_adopted_mutation(tx, ticket.and_then(|t| t.as_ref()))
            .await
            .map_err(FinalizeImageDeleteError::Internal)?;
    }
    Ok(current_usage)
}

async fn recover_image_delete_row(
    state: &AppState,
    row: &ImageDeleteRecoveryRow,
    lease: &ImageRecoveryLease,
) -> Result<(), BffError> {
    match row.phase.as_str() {
        "claimed" => {
            // No side effect was dispatched: rolling the claim back is safe,
            // but only while the row is still claimed and owned by this lease.
            let _ = rollback_image_delete_claim(
                &state.pool,
                &row.operation_id,
                &row.image_id,
                &row.previous_status,
                row.idempotency_store_key.is_some(),
                "claimed",
                lease,
            )
            .await?;
            Ok(())
        }
        "dispatched" => {
            let Some(node_id) = row.node_id.as_deref().filter(|value| !value.is_empty()) else {
                let _ = rollback_image_delete_claim(
                    &state.pool,
                    &row.operation_id,
                    &row.image_id,
                    &row.previous_status,
                    row.idempotency_store_key.is_some(),
                    "dispatched",
                    lease,
                )
                .await?;
                return Ok(());
            };
            if !chv_common::is_safe_id(node_id) {
                let error = BffError::Internal(format!(
                    "image delete recovery row for {} carries an unsafe node_id",
                    row.operation_id
                ));
                mark_image_delete_needs_attention(&state.pool, &row.operation_id, lease, &error)
                    .await?;
                return Ok(());
            }
            let result = match state
                .mutations
                .delete_image(
                    crate::mutations::ImageDeleteSpec {
                        image_id: row.image_id.clone(),
                        operation_id: row.operation_id.clone(),
                        node_id: node_id.to_string(),
                        requested_by: row.requested_by.clone(),
                    },
                    None,
                )
                .await
            {
                Ok(result) => result,
                // #1208: a recovered `dispatched` row may already have
                // deleted the artifact before the crash/restart/backend
                // change. A 422 on this redrive proves only that the redrive
                // hit preflight, not that the original attempt was
                // side-effect-free; never restore the image to `available`.
                Err(error) if is_local_backend_delete_refusal(&error) => {
                    mark_image_delete_needs_attention(
                        &state.pool,
                        &row.operation_id,
                        lease,
                        &error,
                    )
                    .await?;
                    return Ok(());
                }
                Err(error) if definitive_pre_side_effect_delete_failure(&error) => {
                    let _ = rollback_image_delete_claim(
                        &state.pool,
                        &row.operation_id,
                        &row.image_id,
                        &row.previous_status,
                        row.idempotency_store_key.is_some(),
                        "dispatched",
                        lease,
                    )
                    .await?;
                    return Ok(());
                }
                Err(error) => {
                    record_image_delete_retry_error(
                        &state.pool,
                        &row.operation_id,
                        "dispatched",
                        lease,
                        &error,
                    )
                    .await;
                    return Err(error);
                }
            };
            if let Err(error) = validate_image_delete_result(&result, &row.image_id, node_id) {
                record_image_delete_retry_error(
                    &state.pool,
                    &row.operation_id,
                    "dispatched",
                    lease,
                    &error,
                )
                .await;
                return Err(error);
            }
            let now = chv_common::now_unix_ms();
            let updated = sqlx::query(
                "UPDATE image_delete_recovery \
                 SET phase = 'finalize_pending', artifact_deleted = ?, artifact_existed = ?, \
                     artifact_replayed = ?, artifact_path = ?, last_error = NULL, \
                     lease_unix_ms = ?, updated_unix_ms = ? \
                 WHERE operation_id = ? AND phase = 'dispatched' \
                   AND lease_owner = ? AND lease_generation = ?",
            )
            .bind(if result.deleted { 1_i64 } else { 0_i64 })
            .bind(if result.existed { 1_i64 } else { 0_i64 })
            .bind(if result.replayed { 1_i64 } else { 0_i64 })
            .bind(&result.absolute_path)
            .bind(now + IMAGE_DELETE_RECOVERY_LEASE_MS)
            .bind(now)
            .bind(&row.operation_id)
            .bind(&lease.owner)
            .bind(lease.generation)
            .execute(&state.pool)
            .await
            .map_err(|error| {
                BffError::Internal(format!(
                    "failed to persist recovered image delete result: {error}"
                ))
            })?;
            if updated.rows_affected() != 1 {
                return Err(BffError::Internal(
                    "image delete recovery claim disappeared or changed owner while recording result"
                        .to_string(),
                ));
            }
            let pending = ImageDeleteFinalize {
                operation_id: &row.operation_id,
                idempotency_store_key: row.idempotency_store_key.as_deref(),
                image_id: &row.image_id,
                node_id: Some(node_id),
                source_url: row.source_url.as_deref(),
                display_name: row.display_name.as_deref(),
                requested_by: &row.requested_by,
                artifact_deleted: result.deleted,
                artifact_existed: result.existed,
                artifact_replayed: result.replayed,
                artifact_path: Some(result.absolute_path.as_str()),
                lease,
            };
            finalize_recovered_image_delete(state, &pending).await
        }
        "finalize_pending" => {
            let finalize = ImageDeleteFinalize {
                operation_id: &row.operation_id,
                idempotency_store_key: row.idempotency_store_key.as_deref(),
                image_id: &row.image_id,
                node_id: row.node_id.as_deref(),
                source_url: row.source_url.as_deref(),
                display_name: row.display_name.as_deref(),
                requested_by: &row.requested_by,
                artifact_deleted: row.artifact_deleted.unwrap_or(0) != 0,
                artifact_existed: row.artifact_existed.unwrap_or(0) != 0,
                artifact_replayed: row.artifact_replayed.unwrap_or(0) != 0,
                artifact_path: row.artifact_path.as_deref(),
                lease,
            };
            finalize_recovered_image_delete(state, &finalize).await
        }
        "needs_attention" | "completed" => Ok(()),
        other => Err(BffError::Internal(format!(
            "image delete recovery row {} has unknown phase {other}",
            row.operation_id
        ))),
    }
}

async fn finalize_recovered_image_delete(
    state: &AppState,
    finalize: &ImageDeleteFinalize<'_>,
) -> Result<(), BffError> {
    match finalize_image_delete_metadata(&state.pool, None, true, finalize).await {
        Ok(_) => {
            state.cache.invalidate("overview").await;
            Ok(())
        }
        Err(FinalizeImageDeleteError::Validation(error)) => {
            mark_image_delete_needs_attention(
                &state.pool,
                finalize.operation_id,
                finalize.lease,
                &error,
            )
            .await?;
            tracing::error!(
                operation_id = %finalize.operation_id,
                image_id = %finalize.image_id,
                error = ?error,
                "image delete recovery requires operator attention after artifact-side-effect boundary"
            );
            Ok(())
        }
        Err(FinalizeImageDeleteError::Internal(error)) => {
            record_image_delete_retry_error(
                &state.pool,
                finalize.operation_id,
                "finalize_pending",
                finalize.lease,
                &error,
            )
            .await;
            Err(error)
        }
    }
}

async fn prune_terminal_image_delete_recovery(pool: &sqlx::SqlitePool, now: i64) {
    let cutoff = now.saturating_sub(IMAGE_RECOVERY_TERMINAL_RETENTION_MS);
    if let Err(error) = sqlx::query(
        "DELETE FROM image_delete_recovery \
         WHERE operation_id IN ( \
             SELECT operation_id FROM image_delete_recovery \
             WHERE phase = 'completed' AND updated_unix_ms < ? \
             ORDER BY updated_unix_ms ASC LIMIT ? \
         )",
    )
    .bind(cutoff)
    .bind(IMAGE_RECOVERY_PRUNE_BATCH_LIMIT)
    .execute(pool)
    .await
    {
        tracing::warn!(
            ?error,
            "failed to prune terminal image delete recovery rows"
        );
    }
}

/// #1208: sweep stale durable image-delete recovery rows. `claimed` rows are
/// safely rolled back (no CP dispatch happened); `dispatched` and
/// `finalize_pending` rows re-drive the idempotent CP/stord delete with the
/// original operation id and finalize metadata, or retain durable
/// retryable/needs-attention state without ever restoring a missing artifact
/// to `available`.
async fn recover_image_deletes_internal(state: &AppState, include_fresh: bool) -> usize {
    if let Err(error) = ensure_image_delete_recovery_schema(&state.pool).await {
        tracing::warn!(?error, "failed to ensure image delete recovery schema");
        return 0;
    }
    let now = chv_common::now_unix_ms();
    prune_terminal_image_delete_recovery(&state.pool, now).await;
    let rows = if include_fresh {
        sqlx::query_as::<_, ImageDeleteRecoveryRow>(
            "SELECT operation_id, idempotency_store_key, image_id, node_id, source_url, \
                    display_name, requested_by, previous_status, phase, artifact_deleted, \
                    artifact_existed, artifact_replayed, artifact_path \
             FROM image_delete_recovery \
             WHERE phase IN ('claimed', 'dispatched', 'finalize_pending') \
             ORDER BY updated_unix_ms ASC LIMIT ?",
        )
        .bind(IMAGE_DELETE_RECOVERY_BATCH_LIMIT)
        .fetch_all(&state.pool)
        .await
    } else {
        sqlx::query_as::<_, ImageDeleteRecoveryRow>(
            "SELECT operation_id, idempotency_store_key, image_id, node_id, source_url, \
                    display_name, requested_by, previous_status, phase, artifact_deleted, \
                    artifact_existed, artifact_replayed, artifact_path \
             FROM image_delete_recovery \
             WHERE phase IN ('claimed', 'dispatched', 'finalize_pending') AND lease_unix_ms <= ? \
             ORDER BY updated_unix_ms ASC LIMIT ?",
        )
        .bind(now)
        .bind(IMAGE_DELETE_RECOVERY_BATCH_LIMIT)
        .fetch_all(&state.pool)
        .await
    };
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(?error, "failed to query stale image delete recovery rows");
            return 0;
        }
    };
    let mut processed = 0usize;
    for row in rows {
        if delete_operation_is_active(&row.operation_id) {
            continue;
        }
        let owner = chv_common::gen_resource_id();
        let generation = if include_fresh {
            sqlx::query_scalar::<_, i64>(
                "UPDATE image_delete_recovery \
                 SET lease_unix_ms = ?, lease_owner = ?, \
                     lease_generation = lease_generation + 1, updated_unix_ms = ? \
                 WHERE operation_id = ? AND phase = ? \
                   AND phase IN ('claimed', 'dispatched', 'finalize_pending') \
                 RETURNING lease_generation",
            )
            .bind(now + IMAGE_DELETE_RECOVERY_LEASE_MS)
            .bind(&owner)
            .bind(now)
            .bind(&row.operation_id)
            .bind(&row.phase)
            .fetch_optional(&state.pool)
            .await
        } else {
            sqlx::query_scalar::<_, i64>(
                "UPDATE image_delete_recovery \
                 SET lease_unix_ms = ?, lease_owner = ?, \
                     lease_generation = lease_generation + 1, updated_unix_ms = ? \
                 WHERE operation_id = ? AND phase = ? AND lease_unix_ms <= ? \
                 RETURNING lease_generation",
            )
            .bind(now + IMAGE_DELETE_RECOVERY_LEASE_MS)
            .bind(&owner)
            .bind(now)
            .bind(&row.operation_id)
            .bind(&row.phase)
            .bind(now)
            .fetch_optional(&state.pool)
            .await
        };
        let lease = match generation {
            Ok(Some(generation)) => ImageRecoveryLease { owner, generation },
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(
                    operation_id = %row.operation_id,
                    ?error,
                    "failed to acquire image delete recovery lease"
                );
                continue;
            }
        };
        match recover_image_delete_row(state, &row, &lease).await {
            Ok(()) => processed += 1,
            Err(error) => {
                tracing::warn!(
                    operation_id = %row.operation_id,
                    image_id = %row.image_id,
                    phase = %row.phase,
                    ?error,
                    "image delete recovery attempt failed; retry remains durable"
                );
                // Release this recovery lease on transient failure so the next
                // sweep/replay can retry without waiting the full lease. The
                // owner/generation fence prevents clearing another worker's lease.
                let _ = sqlx::query(
                    "UPDATE image_delete_recovery SET lease_unix_ms = ? \
                     WHERE operation_id = ? AND lease_owner = ? AND lease_generation = ? \
                       AND phase NOT IN ('needs_attention', 'completed')",
                )
                .bind(now)
                .bind(&row.operation_id)
                .bind(&lease.owner)
                .bind(lease.generation)
                .execute(&state.pool)
                .await;
            }
        }
    }
    processed
}

/// #1208: sweep stale durable image-delete recovery rows. `claimed` rows are
/// safely rolled back (no CP dispatch happened); `dispatched` and
/// `finalize_pending` rows re-drive the idempotent CP/stord delete with the
/// original operation id and finalize metadata, or retain durable
/// retryable/needs-attention state without ever restoring a missing artifact
/// to `available`.
pub async fn recover_stale_image_deletes(state: &AppState) -> usize {
    recover_image_deletes_internal(state, false).await
}

/// #1208: startup recovery processes every non-terminal delete row because no
/// in-process request from a previous process can still own it, even if its
/// lease has not expired.
pub async fn recover_image_deletes_on_startup(state: &AppState) -> usize {
    recover_image_deletes_internal(state, true).await
}

pub async fn delete_image(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    headers: HeaderMap,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let image_id = payload
        .get("image_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| BffError::BadRequest("missing image_id".into()))?
        .to_string();
    if !chv_common::is_safe_id(&image_id) {
        return Err(BffError::BadRequest(
            "image_id must be a safe identifier".into(),
        ));
    }
    if let Some(value) = payload.get("idempotency_key") {
        if !value.is_string() {
            return Err(BffError::BadRequest(
                "idempotency_key must be a string".into(),
            ));
        }
    }
    let idempotency_key = resolve_image_idempotency_key(
        idempotency_header_key(&headers)?,
        payload
            .get("idempotency_key")
            .and_then(|value| value.as_str())
            .map(str::to_string),
    )?;
    let idempotency_store_key = idempotency_key
        .as_deref()
        .map(|key| format!("{IMAGE_DELETE_IDEMPOTENCY_PREFIX}{key}"));
    ticket.set_resource(Some("image"), Some(&image_id));
    ensure_image_delete_recovery_schema(&state.pool).await?;
    // Replay-time/startup-equivalent recovery: recover any stale durable delete
    // rows before evaluating the new request, so a keyed or unkeyed retry
    // converges from a crashed/failed prior attempt.
    let _ = recover_stale_image_deletes(&state).await;

    if let Some(store_key) = idempotency_store_key.as_deref() {
        let mut conn = state.pool.acquire().await.map_err(|error| {
            BffError::Internal(format!("failed to acquire db connection: {error}"))
        })?;
        if let Some(record) = find_image_operation(&mut conn, store_key).await? {
            drop(conn);
            return replay_image_delete_operation(
                &state,
                &record,
                &image_id,
                idempotency_key.as_deref().unwrap_or_default(),
            )
            .await;
        }
    }

    let operation_id = chv_common::gen_resource_id();
    ticket.set_operation_id(&operation_id);
    let delete_lease = ImageRecoveryLease::for_new_operation();
    let _active_delete = ActiveDeleteRegistration::register(&operation_id);

    // Claim the image for deletion in a short write transaction: re-check
    // references, mark status='deleting' so VM/template create transactions
    // refuse it, record a durable Running idempotency row when a caller key was
    // supplied, and persist the durable recovery/lease row before any CP call.
    let (source_url, display_name, uploaded_node_id, previous_status) = {
        let mut tx = state
            .pool
            .begin_with("BEGIN IMMEDIATE;")
            .await
            .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;
        if let Some(store_key) = idempotency_store_key.as_deref() {
            if let Some(record) = find_image_operation(&mut tx, store_key).await? {
                drop(tx);
                return replay_image_delete_operation(
                    &state,
                    &record,
                    &image_id,
                    idempotency_key.as_deref().unwrap_or_default(),
                )
                .await;
            }
        }
        let row: Option<ImageDeleteSnapshotRow> = sqlx::query_as(
            "SELECT node_id, source_url, display_name, usage_count, status FROM images \
             WHERE image_id = ?",
        )
        .bind(&image_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("db error: {}", e)))?;
        let Some((node_id, source_url, display_name, usage, previous_status)) = row else {
            return Err(BffError::NotFound(format!("image {} not found", image_id)));
        };
        match previous_status.trim().to_ascii_lowercase().as_str() {
            "deleted" => {
                return Err(BffError::NotFound(format!("image {} not found", image_id)));
            }
            "deleting" => {
                return Err(BffError::ClusterApi {
                    status: 409,
                    code: "IMAGE_DELETE_IN_PROGRESS".to_string(),
                    message: format!("image {image_id} is already being deleted"),
                });
            }
            _ => {}
        }
        // #1208 D8: refuse referenced images before any artifact is removed or
        // the metadata row is soft-deleted. Reference checks cover the legacy
        // path-based VM desired-state reference, templates, and boot sets.
        let (vds_refs, template_refs, boot_set_refs) = count_image_references_on(
            &mut tx,
            &image_id,
            source_url.as_deref(),
            display_name.as_deref(),
        )
        .await
        .map_err(|e| BffError::Internal(format!("db error: {}", e)))?;
        if usage > 0 || vds_refs > 0 || template_refs > 0 || boot_set_refs > 0 {
            return Err(image_in_use_error(
                &image_id,
                usage,
                vds_refs,
                template_refs,
                boot_set_refs,
            ));
        }
        let uploaded_node_id = node_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        if let Some(node_id) = uploaded_node_id.as_deref() {
            if !chv_common::is_safe_id(node_id) {
                return Err(BffError::Internal(format!(
                    "image {image_id} row carries an unsafe node_id"
                )));
            }
        }
        let updated = sqlx::query(
            "UPDATE images SET status = 'deleting', updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             WHERE image_id = ? AND status = ?",
        )
        .bind(&image_id)
        .bind(&previous_status)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to claim image delete: {}", e)))?;
        if updated.rows_affected() != 1 {
            return Err(BffError::ClusterApi {
                status: 409,
                code: "IMAGE_DELETE_IN_PROGRESS".to_string(),
                message: format!("image {image_id} changed while its delete was being claimed"),
            });
        }
        if let Some(store_key) = idempotency_store_key.as_deref() {
            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
                  requested_by, correlation_id, requested_at, created_at, updated_at) \
                 VALUES (?, ?, 'image', ?, 'ImageDelete', 'Running', ?, ?, \
                         strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                         strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
            )
            .bind(&operation_id)
            .bind(store_key)
            .bind(&image_id)
            .bind(&claims.sub)
            .bind(&image_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| {
                BffError::Internal(format!(
                    "failed to claim image delete idempotency operation: {error}"
                ))
            })?;
        }
        let now = chv_common::now_unix_ms();
        sqlx::query(
            "INSERT INTO image_delete_recovery \
             (operation_id, idempotency_store_key, image_id, node_id, source_url, display_name, \
              requested_by, previous_status, phase, lease_unix_ms, lease_owner, lease_generation, \
              created_unix_ms, updated_unix_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'claimed', ?, ?, ?, ?, ?)",
        )
        .bind(&operation_id)
        .bind(idempotency_store_key.as_deref())
        .bind(&image_id)
        .bind(uploaded_node_id.as_deref())
        .bind(source_url.as_deref())
        .bind(display_name.as_deref())
        .bind(&claims.sub)
        .bind(&previous_status)
        .bind(now + IMAGE_DELETE_RECOVERY_LEASE_MS)
        .bind(&delete_lease.owner)
        .bind(delete_lease.generation)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|error| {
            BffError::Internal(format!(
                "failed to record image delete recovery claim: {error}"
            ))
        })?;
        tx.commit()
            .await
            .map_err(|e| BffError::Internal(format!("failed to commit image delete claim: {e}")))?;
        (source_url, display_name, uploaded_node_id, previous_status)
    };
    let had_idempotency_claim = idempotency_store_key.is_some();

    let (artifact_deleted, artifact_existed, artifact_replayed, artifact_path) =
        match uploaded_node_id.as_deref() {
            Some(node_id) => {
                // Crossing this durable phase transition is the side-effect
                // boundary: from here on failures retain `deleting` and the
                // recovery claim rather than restoring `available`.
                let now = chv_common::now_unix_ms();
                let dispatched = sqlx::query(
                    "UPDATE image_delete_recovery \
                     SET phase = 'dispatched', lease_unix_ms = ?, updated_unix_ms = ? \
                     WHERE operation_id = ? AND phase = 'claimed' \
                       AND lease_owner = ? AND lease_generation = ?",
                )
                .bind(now + IMAGE_DELETE_RECOVERY_LEASE_MS)
                .bind(now)
                .bind(&operation_id)
                .bind(&delete_lease.owner)
                .bind(delete_lease.generation)
                .execute(&state.pool)
                .await
                .map_err(|e| {
                    BffError::Internal(format!("failed to record image delete dispatch: {e}"))
                })?;
                if dispatched.rows_affected() != 1 {
                    return Err(BffError::Internal(
                        "image delete recovery claim disappeared or changed owner before dispatch"
                            .to_string(),
                    ));
                }
                let result = match state
                    .mutations
                    .delete_image(
                        crate::mutations::ImageDeleteSpec {
                            image_id: image_id.clone(),
                            operation_id: operation_id.clone(),
                            node_id: node_id.to_string(),
                            requested_by: claims.sub.clone(),
                        },
                        ticket.as_ref(),
                    )
                    .await
                {
                    Ok(result) => result,
                    Err(error) => {
                        if definitive_pre_side_effect_delete_failure(&error) {
                            if let Err(rollback_error) = rollback_image_delete_claim(
                                &state.pool,
                                &operation_id,
                                &image_id,
                                &previous_status,
                                had_idempotency_claim,
                                "dispatched",
                                &delete_lease,
                            )
                            .await
                            {
                                tracing::warn!(
                                    %image_id,
                                    %operation_id,
                                    ?rollback_error,
                                    "failed to roll back definitively pre-side-effect image delete claim"
                                );
                            }
                        } else {
                            record_image_delete_retry_error(
                                &state.pool,
                                &operation_id,
                                "dispatched",
                                &delete_lease,
                                &error,
                            )
                            .await;
                        }
                        return Err(error);
                    }
                };
                if let Err(error) = validate_image_delete_result(&result, &image_id, node_id) {
                    // The CP call may have side-effected the artifact despite an
                    // invalid result shape: keep the durable retryable state.
                    record_image_delete_retry_error(
                        &state.pool,
                        &operation_id,
                        "dispatched",
                        &delete_lease,
                        &error,
                    )
                    .await;
                    return Err(error);
                }
                let now = chv_common::now_unix_ms();
                let persisted = sqlx::query(
                    "UPDATE image_delete_recovery \
                     SET phase = 'finalize_pending', artifact_deleted = ?, artifact_existed = ?, \
                         artifact_replayed = ?, artifact_path = ?, last_error = NULL, \
                         lease_unix_ms = ?, updated_unix_ms = ? \
                     WHERE operation_id = ? AND phase = 'dispatched' \
                       AND lease_owner = ? AND lease_generation = ?",
                )
                .bind(if result.deleted { 1_i64 } else { 0_i64 })
                .bind(if result.existed { 1_i64 } else { 0_i64 })
                .bind(if result.replayed { 1_i64 } else { 0_i64 })
                .bind(&result.absolute_path)
                .bind(now + IMAGE_DELETE_RECOVERY_LEASE_MS)
                .bind(now)
                .bind(&operation_id)
                .bind(&delete_lease.owner)
                .bind(delete_lease.generation)
                .execute(&state.pool)
                .await
                .map_err(|e| {
                    BffError::Internal(format!(
                        "failed to persist image delete recovery result: {e}"
                    ))
                })?;
                if persisted.rows_affected() != 1 {
                    return Err(BffError::Internal(
                        "image delete recovery claim disappeared or changed owner while recording result"
                            .to_string(),
                    ));
                }
                (
                    result.deleted,
                    result.existed,
                    result.replayed,
                    Some(result.absolute_path),
                )
            }
            None => {
                let now = chv_common::now_unix_ms();
                let updated = sqlx::query(
                    "UPDATE image_delete_recovery \
                     SET phase = 'finalize_pending', artifact_deleted = 0, artifact_existed = 0, \
                         artifact_replayed = 0, artifact_path = NULL, lease_unix_ms = ?, \
                         updated_unix_ms = ? \
                     WHERE operation_id = ? AND phase = 'claimed' \
                       AND lease_owner = ? AND lease_generation = ?",
                )
                .bind(now + IMAGE_DELETE_RECOVERY_LEASE_MS)
                .bind(now)
                .bind(&operation_id)
                .bind(&delete_lease.owner)
                .bind(delete_lease.generation)
                .execute(&state.pool)
                .await
                .map_err(|e| {
                    BffError::Internal(format!(
                        "failed to mark metadata-only image delete pending finalize: {e}"
                    ))
                })?;
                if updated.rows_affected() != 1 {
                    return Err(BffError::Internal(
                        "image delete recovery claim disappeared or changed owner before metadata-only finalize"
                            .to_string(),
                    ));
                }
                (false, false, false, None)
            }
        };

    let finalize = ImageDeleteFinalize {
        operation_id: &operation_id,
        idempotency_store_key: idempotency_store_key.as_deref(),
        image_id: &image_id,
        node_id: uploaded_node_id.as_deref(),
        source_url: source_url.as_deref(),
        display_name: display_name.as_deref(),
        requested_by: &claims.sub,
        artifact_deleted,
        artifact_existed,
        artifact_replayed,
        artifact_path: artifact_path.as_deref(),
        lease: &delete_lease,
    };
    match finalize_image_delete_metadata(&state.pool, Some(&ticket), false, &finalize).await {
        Ok(usage) => {
            state.cache.invalidate("overview").await;
            Ok(Json(json!({
                "deleted": true,
                "image_id": image_id,
                "was_in_use": false,
                "usage_count": usage,
                "node_id": uploaded_node_id,
                "metadata_only": uploaded_node_id.is_none(),
                "artifact_deleted": artifact_deleted,
                "artifact_existed": artifact_existed,
                "artifact_replayed": artifact_replayed,
                "artifact_path": artifact_path,
                "operation_id": operation_id,
                "replayed": false,
                "idempotency_key": idempotency_key,
            })))
        }
        Err(FinalizeImageDeleteError::Validation(error)) => {
            if uploaded_node_id.is_none() {
                // Metadata-only delete never dispatched an artifact side effect.
                if let Err(rollback_error) = rollback_image_delete_claim(
                    &state.pool,
                    &operation_id,
                    &image_id,
                    &previous_status,
                    had_idempotency_claim,
                    "finalize_pending",
                    &delete_lease,
                )
                .await
                {
                    tracing::warn!(
                        %image_id,
                        %operation_id,
                        ?rollback_error,
                        "failed to roll back metadata-only image delete claim"
                    );
                }
            } else {
                // Artifact side effect may already have happened: never restore
                // `available` and never drop the durable claim. Mark durable
                // needs-attention/failure for operator visibility.
                if let Err(mark_error) = mark_image_delete_needs_attention(
                    &state.pool,
                    &operation_id,
                    &delete_lease,
                    &error,
                )
                .await
                {
                    tracing::warn!(
                        %image_id,
                        %operation_id,
                        ?mark_error,
                        "failed to persist image delete needs-attention state"
                    );
                }
            }
            Err(error)
        }
        Err(FinalizeImageDeleteError::Internal(error)) => {
            record_image_delete_retry_error(
                &state.pool,
                &operation_id,
                "finalize_pending",
                &delete_lease,
                &error,
            )
            .await;
            Err(error)
        }
    }
}

pub(crate) const MAX_IMAGE_UPLOAD_BYTES: u64 = 100 * 1024 * 1024 * 1024;
/// Multipart boundary/metadata overhead allowed above the exact 100 GiB
/// payload cap. The route-scoped Axum body limit uses this so the default
/// 2 MiB limit cannot reject a valid streamed upload; the handler still
/// enforces exact byte, metadata-field, and unknown-field bounds.
const IMAGE_UPLOAD_MULTIPART_OVERHEAD_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const IMAGE_UPLOAD_BODY_LIMIT_BYTES: usize =
    (MAX_IMAGE_UPLOAD_BYTES + IMAGE_UPLOAD_MULTIPART_OVERHEAD_BYTES) as usize;
const IMAGE_UPLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const IMAGE_UPLOAD_SEND_CHUNK_BYTES: usize = 1024 * 1024;
const MAX_UPLOAD_METADATA_FIELD_BYTES: usize = 1024;
const MAX_UNKNOWN_UPLOAD_FIELD_BYTES: usize = 64 * 1024;

struct ImageUploadMeta {
    name: String,
    node_id: String,
    expected_size_bytes: u64,
    format: String,
    expected_sha256: Option<String>,
    os: String,
    architecture: String,
}

/// #1208: cleanup context kept beside the spawned upload task. If the HTTP
/// handler is cancelled or returns early after the control plane may already
/// have published an artifact, the drop monitor either waits for the task
/// outcome and drives durable cleanup/release, or the durable recovery row
/// already recorded by an explicit error path owns the retry.
#[derive(Clone)]
struct UploadReclaimContext {
    mutations: std::sync::Arc<dyn crate::mutations::MutationService>,
    pool: sqlx::SqlitePool,
    operation_id: String,
    image_id: String,
    node_id: String,
    requested_by: String,
    lease: ImageRecoveryLease,
}

struct UploadTaskGuard {
    handle: Option<tokio::task::JoinHandle<Result<crate::mutations::ImageUploadResult, BffError>>>,
    heartbeat: Option<tokio::task::JoinHandle<()>>,
    reclaim: Option<UploadReclaimContext>,
    active_registration: Option<ActiveUploadRegistration>,
    published_artifact: bool,
    failure_reconciled: bool,
    definitive_refusal: bool,
}

impl UploadTaskGuard {
    fn new(
        handle: tokio::task::JoinHandle<Result<crate::mutations::ImageUploadResult, BffError>>,
        heartbeat: tokio::task::JoinHandle<()>,
        reclaim: UploadReclaimContext,
        active_registration: ActiveUploadRegistration,
    ) -> Self {
        Self {
            handle: Some(handle),
            heartbeat: Some(heartbeat),
            reclaim: Some(reclaim),
            active_registration: Some(active_registration),
            published_artifact: false,
            failure_reconciled: false,
            definitive_refusal: false,
        }
    }

    fn abort_heartbeat(&mut self) {
        if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.abort();
        }
    }

    async fn finish(&mut self) -> Result<crate::mutations::ImageUploadResult, BffError> {
        let result = {
            let handle = self.handle.as_mut().ok_or_else(|| {
                BffError::Internal("image upload task was already finished".into())
            })?;
            match handle.await {
                Ok(result) => result,
                Err(error) if error.is_cancelled() => Err(BffError::ClusterApi {
                    status: 408,
                    code: "UPLOAD_CANCELLED".to_string(),
                    message: "image upload was cancelled".to_string(),
                }),
                Err(error) => Err(BffError::Internal(format!(
                    "image upload task failed: {error}"
                ))),
            }
        };
        self.handle = None;
        match &result {
            Ok(_) => {
                // Keep the cleanup guard armed until the caller commits image
                // metadata or confirms artifact cleanup.
                self.published_artifact = true;
            }
            Err(error) => {
                if definitive_pre_publication_upload_refusal(error) && self.reclaim.is_some() {
                    // Keep the recovery heartbeat and active marker alive
                    // until the absence proof is durably persisted; a
                    // transition failure must not let recovery adopt a row
                    // whose phase still says `uploading`/`cleanup_pending`.
                    self.definitive_refusal = true;
                    let outcome = if let Some(ctx) = self.reclaim.clone() {
                        confirm_upload_absence_and_release_durable(
                            &ctx.pool,
                            &ctx.mutations,
                            &ctx.image_id,
                            &ctx.operation_id,
                            &ctx.lease,
                        )
                        .await
                    } else {
                        UploadAbsenceReleaseOutcome::TransitionFailed
                    };
                    match outcome {
                        UploadAbsenceReleaseOutcome::Released
                        | UploadAbsenceReleaseOutcome::ReleasePending => {
                            // `cleanup_confirmed` already proves absence
                            // durably; if release failed, recovery retries
                            // release only and never issues a delete.
                            self.note_failure_reconciled(true);
                        }
                        UploadAbsenceReleaseOutcome::TransitionFailed => {
                            // Hand the still-proven definitive refusal to the
                            // drop monitor, which retries proof persistence
                            // with the lease heartbeat still running and
                            // never falls back to artifact delete.
                            self.failure_reconciled = false;
                        }
                    }
                } else {
                    // The spawned upload task is definitively terminal here,
                    // so it is safe to stop refreshing the lease and hand
                    // cleanup to durable recovery.
                    self.abort_heartbeat();
                    if let Some(ctx) = self.reclaim.as_ref() {
                        if let Err(db_error) = mark_upload_cleanup_pending(
                            &ctx.pool,
                            &ctx.operation_id,
                            &ctx.lease,
                            &bounded_recovery_error(error),
                        )
                        .await
                        {
                            tracing::warn!(
                                operation_id = %ctx.operation_id,
                                ?db_error,
                                "failed to record image upload cleanup opportunity after task error"
                            );
                        }
                    }
                    // Durable recovery owns any later cleanup/release retry.
                    self.failure_reconciled = true;
                }
            }
        }
        result
    }

    fn metadata_committed(&mut self) {
        self.abort_heartbeat();
        self.published_artifact = true;
        self.reclaim = None;
        self.active_registration = None;
        self.failure_reconciled = false;
    }

    fn note_failure_reconciled(&mut self, confirmed_cleanup: bool) {
        self.abort_heartbeat();
        if confirmed_cleanup {
            self.definitive_refusal = false;
            self.reclaim = None;
            self.active_registration = None;
            self.failure_reconciled = false;
        } else {
            // The durable recovery row now carries the unconfirmed cleanup and
            // reservation; keep the guard from issuing a duplicate immediate
            // cleanup on drop while retaining its context until return.
            self.failure_reconciled = true;
        }
    }
}

impl Drop for UploadTaskGuard {
    fn drop(&mut self) {
        let handle = self.handle.take();
        let heartbeat = self.heartbeat.take();
        let reclaim = self.reclaim.take();
        let active_registration = self.active_registration.take();
        let Some(ctx) = reclaim else {
            if let Some(heartbeat) = heartbeat {
                heartbeat.abort();
            }
            if let Some(handle) = handle {
                handle.abort();
            }
            drop(active_registration);
            return;
        };
        if self.failure_reconciled {
            if let Some(heartbeat) = heartbeat {
                heartbeat.abort();
            }
            if let Some(handle) = handle {
                handle.abort();
            }
            drop(active_registration);
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            // No executor to drive bounded cleanup: terminate the upload task
            // explicitly and let durable recovery retry after the lease
            // expires. The in-process active marker is dropped so recovery may
            // take over only after this task has been aborted.
            if let Some(heartbeat) = heartbeat {
                heartbeat.abort();
            }
            if let Some(handle) = handle {
                handle.abort();
            }
            drop(active_registration);
            return;
        };
        let published_artifact = self.published_artifact;
        let guard_definitive_refusal = self.definitive_refusal;
        runtime.spawn(async move {
            // Keep the recovery lease heartbeat alive until the spawned upload
            // task is definitively terminal: cancellation or a drop monitor
            // must never stop refreshing while the task could still publish.
            let _active_registration = active_registration;
            let heartbeat = heartbeat;
            let outcome = match handle {
                Some(mut handle) => {
                    match tokio::time::timeout(Duration::from_secs(60), &mut handle).await {
                        Ok(result) => Some(result),
                        Err(_) => {
                            // Bounded cancel + await terminal completion before
                            // stopping the heartbeat or trusting cleanup.
                            handle.abort();
                            let _ = handle.await;
                            None
                        }
                    }
                }
                None => None,
            };
            let definitive_refusal = guard_definitive_refusal
                || matches!(
                    &outcome,
                    Some(Ok(Err(error))) if definitive_pre_publication_upload_refusal(error)
                );
            if let Some(Ok(Err(error))) = &outcome {
                tracing::warn!(
                    operation_id = %ctx.operation_id,
                    error = %bounded_recovery_error(error),
                    definitive_refusal,
                    "image upload task failed after handler cancellation; reconciling artifact absence or reclaim"
                );
            } else if outcome.is_none() && !published_artifact && !definitive_refusal {
                tracing::warn!(
                    operation_id = %ctx.operation_id,
                    "image upload task was cancelled before completion; reclaiming any partial artifact"
                );
            }
            if definitive_refusal {
                // Definitive pre-publication refusals must never fall back to
                // artifact delete. Retry persisting the absence proof while
                // the lease heartbeat and active marker remain alive.
                let mut final_outcome = UploadAbsenceReleaseOutcome::TransitionFailed;
                for attempt in 0..DEFINITIVE_REFUSAL_PROOF_ATTEMPTS {
                    final_outcome = confirm_upload_absence_and_release_durable(
                        &ctx.pool,
                        &ctx.mutations,
                        &ctx.image_id,
                        &ctx.operation_id,
                        &ctx.lease,
                    )
                    .await;
                    match final_outcome {
                        UploadAbsenceReleaseOutcome::Released
                        | UploadAbsenceReleaseOutcome::ReleasePending => break,
                        UploadAbsenceReleaseOutcome::TransitionFailed => {
                            if attempt + 1 < DEFINITIVE_REFUSAL_PROOF_ATTEMPTS {
                                tokio::time::sleep(DEFINITIVE_REFUSAL_PROOF_RETRY_DELAY).await;
                            }
                        }
                    }
                }
                if let Some(heartbeat) = heartbeat {
                    heartbeat.abort();
                }
                if final_outcome == UploadAbsenceReleaseOutcome::TransitionFailed {
                    tracing::warn!(
                        operation_id = %ctx.operation_id,
                        "failed to persist pre-publication refusal absence proof after bounded retries; refusing artifact delete"
                    );
                }
                return;
            }
            if let Some(heartbeat) = heartbeat {
                heartbeat.abort();
            }
            // The task is terminal now, but cancellation may have happened
            // after the handler's metadata transaction committed. The durable
            // phase is authoritative: only `uploading`/`cleanup_pending` may
            // delete the artifact; `committed`/`cleanup_confirmed` must keep
            // the image row and only release the upload reservation.
            let phase: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
                "SELECT phase FROM image_upload_recovery \
                 WHERE operation_id = ? AND lease_owner = ? AND lease_generation = ?",
            )
            .bind(&ctx.operation_id)
            .bind(&ctx.lease.owner)
            .bind(ctx.lease.generation)
            .fetch_optional(&ctx.pool)
            .await;
            match phase {
                Ok(Some(phase)) if matches!(phase.as_str(), "committed" | "cleanup_confirmed") => {
                    match ctx.mutations.release_image_upload(&ctx.operation_id).await {
                        Ok(()) => {
                            if let Err(db_error) = mark_upload_released(
                                &ctx.pool,
                                &ctx.operation_id,
                                &ctx.lease,
                            )
                            .await
                            {
                                tracing::warn!(
                                    operation_id = %ctx.operation_id,
                                    error = ?db_error,
                                    "cancelled handler released upload reservation but failed to mark recovery row released"
                                );
                            }
                        }
                        Err(error) => {
                            tracing::warn!(
                                operation_id = %ctx.operation_id,
                                ?error,
                                "cancelled handler failed to release committed upload reservation; durable retry retained"
                            );
                            record_upload_release_error(
                                &ctx.pool,
                                &ctx.operation_id,
                                &phase,
                                &ctx.lease,
                                &error,
                            )
                            .await;
                        }
                    }
                }
                Ok(Some(phase)) if matches!(phase.as_str(), "uploading" | "cleanup_pending") => {
                    let _ = cleanup_and_release_upload_durable(
                        &ctx.pool,
                        &ctx.mutations,
                        &ctx.image_id,
                        &ctx.node_id,
                        &ctx.operation_id,
                        &ctx.requested_by,
                        &ctx.lease,
                    )
                    .await;
                }
                Ok(Some(phase)) if phase == "released" => {}
                Ok(Some(phase)) => {
                    tracing::warn!(
                        operation_id = %ctx.operation_id,
                        phase = %phase,
                        "cancelled upload monitor leaving unexpected recovery phase to durable recovery"
                    );
                }
                Ok(None) => {
                    tracing::warn!(
                        operation_id = %ctx.operation_id,
                        "cancelled upload monitor lost recovery ownership; leaving durable recovery"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        operation_id = %ctx.operation_id,
                        ?error,
                        "cancelled upload monitor could not read recovery phase; leaving durable recovery"
                    );
                }
            }
        });
    }
}

async fn read_bounded_multipart_text(
    field: &mut axum::extract::multipart::Field<'_>,
    max_bytes: usize,
    field_name: &str,
) -> Result<String, BffError> {
    let mut bytes = Vec::new();
    loop {
        let next = tokio::time::timeout(IMAGE_UPLOAD_IDLE_TIMEOUT, field.chunk())
            .await
            .map_err(|_| BffError::ClusterApi {
                status: 408,
                code: "UPLOAD_CANCELLED".to_string(),
                message: format!("timed out waiting for multipart field '{field_name}'"),
            })?
            .map_err(|error| {
                BffError::BadRequest(format!("invalid multipart field '{field_name}': {error}"))
            })?;
        let Some(chunk) = next else { break };
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(BffError::BadRequest(format!(
                "multipart field '{field_name}' exceeds the {max_bytes}-byte metadata bound"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| {
        BffError::BadRequest(format!("multipart field '{field_name}' is not valid UTF-8"))
    })
}

async fn drain_ignored_multipart_field(
    field: &mut axum::extract::multipart::Field<'_>,
) -> Result<(), BffError> {
    let mut total = 0usize;
    loop {
        let next = tokio::time::timeout(IMAGE_UPLOAD_IDLE_TIMEOUT, field.chunk())
            .await
            .map_err(|_| BffError::ClusterApi {
                status: 408,
                code: "UPLOAD_CANCELLED".to_string(),
                message: "timed out waiting for multipart metadata".to_string(),
            })?
            .map_err(|error| BffError::BadRequest(format!("multipart error: {error}")))?;
        let Some(chunk) = next else { break };
        total = total.saturating_add(chunk.len());
        if total > MAX_UNKNOWN_UPLOAD_FIELD_BYTES {
            return Err(BffError::BadRequest(
                "unknown multipart metadata field exceeds the bounded size".to_string(),
            ));
        }
    }
    Ok(())
}

fn normalize_upload_expected_sha(raw: &str) -> Result<String, BffError> {
    let trimmed = raw.trim();
    let hex_part = trimmed.strip_prefix("sha256:").unwrap_or(trimmed);
    if hex_part.len() != 64 || !hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(BffError::BadRequest(
            "expected_sha256 must be 64 hex characters or sha256:<64 hex>".to_string(),
        ));
    }
    Ok(format!("sha256:{}", hex_part.to_ascii_lowercase()))
}

#[allow(clippy::too_many_arguments)]
fn validate_upload_meta(
    name: Option<String>,
    node_id: Option<String>,
    expected_size_bytes: Option<String>,
    format: Option<String>,
    expected_sha256: Option<String>,
    checksum: Option<String>,
    os: Option<String>,
    architecture: Option<String>,
) -> Result<ImageUploadMeta, BffError> {
    let name = name
        .map(|value| value.trim().to_string())
        .ok_or_else(|| BffError::BadRequest("missing name".into()))?;
    if !super::vms::is_valid_display_name(&name) {
        return Err(BffError::BadRequest(
            "name must match ^[A-Za-z0-9 ._-]{1,64}$".into(),
        ));
    }
    let node_id = node_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| BffError::BadRequest("missing node_id".into()))?;
    if !chv_common::is_safe_id(&node_id) {
        return Err(BffError::BadRequest(
            "node_id must be a safe identifier".into(),
        ));
    }
    let raw_size = expected_size_bytes
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| BffError::BadRequest("missing expected_size_bytes".into()))?;
    let expected_size_bytes = raw_size.parse::<u64>().map_err(|_| {
        BffError::BadRequest("expected_size_bytes must be a decimal byte count".into())
    })?;
    if expected_size_bytes == 0 {
        return Err(BffError::BadRequest(
            "expected_size_bytes must be positive".into(),
        ));
    }
    if expected_size_bytes > MAX_IMAGE_UPLOAD_BYTES {
        return Err(BffError::BadRequest(format!(
            "expected_size_bytes exceeds the {MAX_IMAGE_UPLOAD_BYTES} byte cap"
        )));
    }
    let format = format
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "qcow2".to_string());
    if format != "qcow2" {
        return Err(BffError::BadRequest(
            "only format 'qcow2' is supported for streamed image upload".into(),
        ));
    }
    let expected_sha256 = match (expected_sha256, checksum) {
        (Some(a), Some(b)) => {
            let a = normalize_upload_expected_sha(&a)?;
            let b = normalize_upload_expected_sha(&b)?;
            if a != b {
                return Err(BffError::BadRequest(
                    "expected_sha256 and checksum disagree".into(),
                ));
            }
            Some(a)
        }
        (Some(a), None) | (None, Some(a)) => Some(normalize_upload_expected_sha(&a)?),
        (None, None) => None,
    };
    Ok(ImageUploadMeta {
        name,
        node_id,
        expected_size_bytes,
        format,
        expected_sha256,
        os: os.unwrap_or_default().trim().to_string(),
        architecture: super::images::normalize_architecture_token(
            architecture.unwrap_or_default().as_str(),
        ),
    })
}

fn validate_upload_result(
    result: &crate::mutations::ImageUploadResult,
    image_id: &str,
    node_id: &str,
    expected_size_bytes: u64,
    expected_sha256: Option<&str>,
) -> Result<(), BffError> {
    if result.image_id != image_id || result.node_id != node_id {
        return Err(BffError::Internal(
            "control plane returned a mismatched image upload identity".to_string(),
        ));
    }
    if result.format != "qcow2" {
        return Err(BffError::Internal(
            "control plane returned an unsupported image format".to_string(),
        ));
    }
    if result.size_bytes != expected_size_bytes {
        return Err(BffError::Internal(
            "control plane returned an image size different from the verified upload".to_string(),
        ));
    }
    let Some(sha_hex) = result.sha256.strip_prefix("sha256:") else {
        return Err(BffError::Internal(
            "control plane returned a non-canonical image checksum".to_string(),
        ));
    };
    if sha_hex.len() != 64
        || !sha_hex
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    {
        return Err(BffError::Internal(
            "control plane returned a non-canonical image checksum".to_string(),
        ));
    }
    if let Some(expected) = expected_sha256 {
        let expected_hex = expected.strip_prefix("sha256:").unwrap_or(expected);
        if !expected_hex.eq_ignore_ascii_case(sha_hex) {
            return Err(BffError::Internal(
                "control plane returned an image checksum different from the verified upload"
                    .to_string(),
            ));
        }
    }
    let path = result.absolute_path.as_str();
    let path_obj = Path::new(path);
    let expected_name = format!("{image_id}.qcow2");
    if !path.starts_with('/')
        || path.contains('\0')
        || path.chars().any(|c| c.is_control())
        || !path_obj.is_absolute()
        || path_obj.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
        || path_obj.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str())
    {
        return Err(BffError::Internal(
            "control plane returned an unsafe image runtime path".into(),
        ));
    }
    Ok(())
}

const IMAGE_UPLOAD_RECOVERY_LEASE_MS: i64 = 60_000;
const IMAGE_UPLOAD_RECOVERY_BATCH_LIMIT: i64 = 32;

async fn ensure_image_upload_recovery_schema(pool: &sqlx::SqlitePool) -> Result<(), BffError> {
    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS image_upload_recovery (
            operation_id TEXT PRIMARY KEY,
            image_id TEXT NOT NULL,
            node_id TEXT NOT NULL,
            idempotency_store_key TEXT,
            requested_by TEXT NOT NULL,
            expected_size_bytes INTEGER NOT NULL,
            phase TEXT NOT NULL CHECK (phase IN (
                'uploading', 'committed', 'cleanup_pending',
                'cleanup_confirmed', 'released'
            )),
            last_error TEXT,
            lease_unix_ms INTEGER NOT NULL,
            lease_owner TEXT,
            lease_generation INTEGER NOT NULL DEFAULT 0,
            created_unix_ms INTEGER NOT NULL,
            updated_unix_ms INTEGER NOT NULL
        )
        "#,
    )
    .execute(pool)
    .await
    .map_err(|error| {
        BffError::Internal(format!(
            "failed to initialize image upload recovery table: {error}"
        ))
    })?;
    ensure_sqlite_column(
        pool,
        "image_upload_recovery",
        "lease_owner",
        "lease_owner TEXT",
    )
    .await?;
    ensure_sqlite_column(
        pool,
        "image_upload_recovery",
        "lease_generation",
        "lease_generation INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS image_upload_recovery_phase_lease_idx \
         ON image_upload_recovery (phase, lease_unix_ms)",
    )
    .execute(pool)
    .await
    .map_err(|error| {
        BffError::Internal(format!(
            "failed to initialize image upload recovery index: {error}"
        ))
    })?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS image_upload_recovery_phase_updated_idx \
         ON image_upload_recovery (phase, updated_unix_ms)",
    )
    .execute(pool)
    .await
    .map_err(|error| {
        BffError::Internal(format!(
            "failed to initialize image upload recovery retention index: {error}"
        ))
    })?;
    Ok(())
}

/// #1208: ensure the code-initialized BFF recovery tables exist. No control
/// plane migration is required or modified.
pub async fn ensure_image_recovery_schema(pool: &sqlx::SqlitePool) -> Result<(), BffError> {
    ensure_image_delete_recovery_schema(pool).await?;
    ensure_image_upload_recovery_schema(pool).await
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct ImageUploadRecoveryRow {
    operation_id: String,
    image_id: String,
    node_id: String,
    requested_by: String,
    phase: String,
    lease_unix_ms: i64,
}

async fn record_upload_recovery_row(
    pool: &sqlx::SqlitePool,
    operation_id: &str,
    image_id: &str,
    node_id: &str,
    idempotency_store_key: Option<&str>,
    requested_by: &str,
    expected_size_bytes: u64,
) -> Result<ImageRecoveryLease, BffError> {
    let now = chv_common::now_unix_ms();
    let lease = ImageRecoveryLease::for_new_operation();
    let expected_size = i64::try_from(expected_size_bytes).map_err(|_| {
        BffError::Internal("upload size does not fit in durable recovery state".to_string())
    })?;
    sqlx::query(
        "INSERT INTO image_upload_recovery \
         (operation_id, image_id, node_id, idempotency_store_key, requested_by, \
          expected_size_bytes, phase, lease_unix_ms, lease_owner, lease_generation, \
          created_unix_ms, updated_unix_ms) \
         VALUES (?, ?, ?, ?, ?, ?, 'uploading', ?, ?, ?, ?, ?)",
    )
    .bind(operation_id)
    .bind(image_id)
    .bind(node_id)
    .bind(idempotency_store_key)
    .bind(requested_by)
    .bind(expected_size)
    .bind(now + IMAGE_UPLOAD_RECOVERY_LEASE_MS)
    .bind(&lease.owner)
    .bind(lease.generation)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await
    .map_err(|error| {
        BffError::Internal(format!(
            "failed to record durable image upload recovery state: {error}"
        ))
    })?;
    Ok(lease)
}

fn spawn_upload_recovery_heartbeat(
    pool: sqlx::SqlitePool,
    operation_id: String,
    lease: ImageRecoveryLease,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let interval = std::time::Duration::from_millis(
            u64::try_from(IMAGE_UPLOAD_RECOVERY_LEASE_MS / 3).unwrap_or(20_000),
        );
        let mut ticker = tokio::time::interval(interval);
        // Consume the immediate first tick; the row was just inserted with a
        // full lease.
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let now = chv_common::now_unix_ms();
            if let Err(error) = sqlx::query(
                "UPDATE image_upload_recovery SET lease_unix_ms = ?, updated_unix_ms = ? \
                 WHERE operation_id = ? AND phase = 'uploading' \
                   AND lease_owner = ? AND lease_generation = ?",
            )
            .bind(now + IMAGE_UPLOAD_RECOVERY_LEASE_MS)
            .bind(now)
            .bind(&operation_id)
            .bind(&lease.owner)
            .bind(lease.generation)
            .execute(&pool)
            .await
            {
                tracing::warn!(
                    %operation_id,
                    ?error,
                    "failed to refresh image upload recovery lease"
                );
            }
        }
    })
}

async fn mark_upload_cleanup_pending(
    pool: &sqlx::SqlitePool,
    operation_id: &str,
    lease: &ImageRecoveryLease,
    error: &str,
) -> Result<(), BffError> {
    let now = chv_common::now_unix_ms();
    sqlx::query(
        "UPDATE image_upload_recovery \
         SET phase = 'cleanup_pending', last_error = ?, lease_unix_ms = ?, updated_unix_ms = ? \
         WHERE operation_id = ? AND phase IN ('uploading', 'cleanup_pending') \
           AND lease_owner = ? AND lease_generation = ?",
    )
    .bind(error.chars().take(512).collect::<String>())
    .bind(now)
    .bind(now)
    .bind(operation_id)
    .bind(&lease.owner)
    .bind(lease.generation)
    .execute(pool)
    .await
    .map_err(|db_error| {
        BffError::Internal(format!(
            "failed to record upload cleanup pending: {db_error}"
        ))
    })?;
    Ok(())
}

async fn mark_upload_released(
    pool: &sqlx::SqlitePool,
    operation_id: &str,
    lease: &ImageRecoveryLease,
) -> Result<(), BffError> {
    let now = chv_common::now_unix_ms();
    sqlx::query(
        "UPDATE image_upload_recovery \
         SET phase = 'released', last_error = NULL, lease_unix_ms = 0, lease_owner = NULL, \
             updated_unix_ms = ? \
         WHERE operation_id = ? AND phase IN ('committed', 'cleanup_confirmed') \
           AND lease_owner = ? AND lease_generation = ?",
    )
    .bind(now)
    .bind(operation_id)
    .bind(&lease.owner)
    .bind(lease.generation)
    .execute(pool)
    .await
    .map_err(|db_error| {
        BffError::Internal(format!(
            "failed to record upload reservation release: {db_error}"
        ))
    })?;
    Ok(())
}

async fn record_upload_release_error(
    pool: &sqlx::SqlitePool,
    operation_id: &str,
    phase: &str,
    lease: &ImageRecoveryLease,
    error: &BffError,
) {
    let now = chv_common::now_unix_ms();
    if let Err(db_error) = sqlx::query(
        "UPDATE image_upload_recovery \
         SET last_error = ?, lease_unix_ms = ?, updated_unix_ms = ? \
         WHERE operation_id = ? AND phase = ? \
           AND lease_owner = ? AND lease_generation = ?",
    )
    .bind(bounded_recovery_error(error))
    .bind(now)
    .bind(now)
    .bind(operation_id)
    .bind(phase)
    .bind(&lease.owner)
    .bind(lease.generation)
    .execute(pool)
    .await
    {
        tracing::warn!(
            %operation_id,
            error = %db_error,
            "failed to record upload release retry state"
        );
    }
}

const DEFINITIVE_REFUSAL_PROOF_ATTEMPTS: usize = 3;
const DEFINITIVE_REFUSAL_PROOF_RETRY_DELAY: Duration = Duration::from_millis(250);

/// Outcome of persisting a definitive pre-publication absence proof and
/// releasing its upload reservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UploadAbsenceReleaseOutcome {
    /// `cleanup_confirmed` was persisted, the reservation released, and the
    /// recovery row marked `released`.
    Released,
    /// `cleanup_confirmed` was durably persisted and release was attempted but
    /// not confirmed. Durable release-only recovery owns retry; delete must
    /// never be invoked.
    ReleasePending,
    /// The `cleanup_confirmed` proof could not be persisted under the current
    /// owner/generation fence. The caller must keep the heartbeat/active
    /// marker alive and retry instead of suppressing cleanup or falling back
    /// to delete.
    TransitionFailed,
}

/// #1208: persist that a definitive pre-publication upload refusal proved no
/// artifact/temp was created, then release the CP reservation. Reusing the
/// existing `cleanup_confirmed` phase makes the proof durable before release:
/// crash/periodic recovery only retries `release_image_upload` under the same
/// owner/generation fence and never issues an impossible delete. If release
/// fails, `cleanup_confirmed` plus `last_error` retains the retry state.
async fn confirm_upload_absence_and_release_durable(
    pool: &sqlx::SqlitePool,
    mutations: &std::sync::Arc<dyn crate::mutations::MutationService>,
    image_id: &str,
    operation_id: &str,
    lease: &ImageRecoveryLease,
) -> UploadAbsenceReleaseOutcome {
    let now = chv_common::now_unix_ms();
    let transitioned = match sqlx::query(
        "UPDATE image_upload_recovery \
         SET phase = 'cleanup_confirmed', last_error = NULL, lease_unix_ms = 0, \
             updated_unix_ms = ? \
         WHERE operation_id = ? AND phase IN ('uploading', 'cleanup_pending', 'cleanup_confirmed') \
           AND lease_owner = ? AND lease_generation = ?",
    )
    .bind(now)
    .bind(operation_id)
    .bind(&lease.owner)
    .bind(lease.generation)
    .execute(pool)
    .await
    {
        Ok(result) => result.rows_affected() == 1,
        Err(db_error) => {
            tracing::warn!(
                %image_id,
                %operation_id,
                error = %db_error,
                "failed to record confirmed image upload absence after pre-publication refusal"
            );
            false
        }
    };
    if !transitioned {
        return UploadAbsenceReleaseOutcome::TransitionFailed;
    }
    match mutations.release_image_upload(operation_id).await {
        Ok(()) => {
            if let Err(db_error) = mark_upload_released(pool, operation_id, lease).await {
                tracing::warn!(
                    %image_id,
                    %operation_id,
                    error = ?db_error,
                    "released upload reservation but failed to mark pre-publication refusal released"
                );
                UploadAbsenceReleaseOutcome::ReleasePending
            } else {
                UploadAbsenceReleaseOutcome::Released
            }
        }
        Err(error) => {
            tracing::warn!(
                %image_id,
                %operation_id,
                ?error,
                "confirmed image upload absence but failed to release upload reservation; durable retry retained"
            );
            record_upload_release_error(pool, operation_id, "cleanup_confirmed", lease, &error)
                .await;
            UploadAbsenceReleaseOutcome::ReleasePending
        }
    }
}

/// #1208: assume every post-result BFF failure must reclaim the published node
/// artifact. The cleanup/release outcome is recorded durably before returning:
/// confirmed absence releases the CP reservation (retaining `cleanup_confirmed`
/// for retry if the release RPC fails); unconfirmed cleanup stays
/// `cleanup_pending` and never releases the reservation.
async fn cleanup_and_release_upload_durable(
    pool: &sqlx::SqlitePool,
    mutations: &std::sync::Arc<dyn crate::mutations::MutationService>,
    image_id: &str,
    node_id: &str,
    operation_id: &str,
    requested_by: &str,
    lease: &ImageRecoveryLease,
) -> bool {
    let cleanup = mutations
        .delete_image(
            crate::mutations::ImageDeleteSpec {
                image_id: image_id.to_string(),
                // Reuse the upload operation id so repeated recovery drives the
                // same idempotent CP/stord delete claim.
                operation_id: operation_id.to_string(),
                node_id: node_id.to_string(),
                requested_by: requested_by.to_string(),
            },
            None,
        )
        .await;
    let (confirmed, error_text) = match cleanup {
        Ok(result) => match validate_image_delete_result(&result, image_id, node_id) {
            Ok(()) => {
                let absent = result.deleted || !result.existed;
                let detail = if absent {
                    None
                } else {
                    Some(
                        "image cleanup did not confirm artifact deletion; retaining upload reservation"
                            .to_string(),
                    )
                };
                (absent, detail)
            }
            Err(error) => (
                false,
                Some(format!(
                    "image cleanup returned an invalid result; retaining upload reservation: {error:?}"
                )),
            ),
        },
        Err(cleanup_error) => (
            false,
            Some(format!(
                "failed to reclaim image artifact after upload failure; retaining upload reservation: {cleanup_error:?}"
            )),
        ),
    };
    if confirmed {
        let now = chv_common::now_unix_ms();
        if let Err(db_error) = sqlx::query(
            "UPDATE image_upload_recovery \
             SET phase = 'cleanup_confirmed', last_error = NULL, lease_unix_ms = 0, \
                 updated_unix_ms = ? \
             WHERE operation_id = ? AND phase IN ('uploading', 'cleanup_pending') \
               AND lease_owner = ? AND lease_generation = ?",
        )
        .bind(now)
        .bind(operation_id)
        .bind(&lease.owner)
        .bind(lease.generation)
        .execute(pool)
        .await
        {
            tracing::warn!(
                %image_id,
                %operation_id,
                error = %db_error,
                "confirmed image cleanup but failed to record cleanup_confirmed"
            );
        }
        match mutations.release_image_upload(operation_id).await {
            Ok(()) => {
                if let Err(db_error) = mark_upload_released(pool, operation_id, lease).await {
                    tracing::warn!(
                        %image_id,
                        %operation_id,
                        error = ?db_error,
                        "released upload reservation but failed to mark recovery row released"
                    );
                }
            }
            Err(error) => {
                tracing::warn!(
                    %image_id,
                    %operation_id,
                    ?error,
                    "confirmed image cleanup but failed to release upload reservation; durable retry retained"
                );
                record_upload_release_error(pool, operation_id, "cleanup_confirmed", lease, &error)
                    .await;
            }
        }
        true
    } else {
        let detail = error_text.unwrap_or_else(|| {
            "image cleanup did not confirm artifact deletion; retaining upload reservation"
                .to_string()
        });
        if let Err(db_error) =
            mark_upload_cleanup_pending(pool, operation_id, lease, detail.as_str()).await
        {
            tracing::warn!(
                %image_id,
                %operation_id,
                error = ?db_error,
                "failed to record unconfirmed upload cleanup state"
            );
        }
        false
    }
}

async fn reconcile_failed_image_upload(
    guard: &mut UploadTaskGuard,
    original: BffError,
) -> BffError {
    if let Some(ctx) = guard.reclaim.clone() {
        let confirmed = cleanup_and_release_upload_durable(
            &ctx.pool,
            &ctx.mutations,
            &ctx.image_id,
            &ctx.node_id,
            &ctx.operation_id,
            &ctx.requested_by,
            &ctx.lease,
        )
        .await;
        guard.note_failure_reconciled(confirmed);
    }
    original
}

async fn process_upload_recovery_row(
    pool: &sqlx::SqlitePool,
    mutations: &std::sync::Arc<dyn crate::mutations::MutationService>,
    row: &ImageUploadRecoveryRow,
    lease: &ImageRecoveryLease,
) -> Result<(), BffError> {
    match row.phase.as_str() {
        "uploading" | "cleanup_pending" => {
            let confirmed = cleanup_and_release_upload_durable(
                pool,
                mutations,
                &row.image_id,
                &row.node_id,
                &row.operation_id,
                &row.requested_by,
                lease,
            )
            .await;
            if confirmed {
                Ok(())
            } else {
                Err(BffError::Internal(
                    "durable image upload cleanup not confirmed; retry retained".to_string(),
                ))
            }
        }
        "committed" | "cleanup_confirmed" => {
            match mutations.release_image_upload(&row.operation_id).await {
                Ok(()) => mark_upload_released(pool, &row.operation_id, lease).await,
                Err(error) => {
                    record_upload_release_error(pool, &row.operation_id, &row.phase, lease, &error)
                        .await;
                    Err(error)
                }
            }
        }
        "released" => Ok(()),
        other => Err(BffError::Internal(format!(
            "image upload recovery row {} has unknown phase {other}",
            row.operation_id
        ))),
    }
}

async fn prune_terminal_image_upload_recovery(pool: &sqlx::SqlitePool, now: i64) {
    let cutoff = now.saturating_sub(IMAGE_RECOVERY_TERMINAL_RETENTION_MS);
    if let Err(error) = sqlx::query(
        "DELETE FROM image_upload_recovery \
         WHERE operation_id IN ( \
             SELECT operation_id FROM image_upload_recovery \
             WHERE phase = 'released' AND updated_unix_ms < ? \
             ORDER BY updated_unix_ms ASC LIMIT ? \
         )",
    )
    .bind(cutoff)
    .bind(IMAGE_RECOVERY_PRUNE_BATCH_LIMIT)
    .execute(pool)
    .await
    {
        tracing::warn!(
            ?error,
            "failed to prune terminal image upload recovery rows"
        );
    }
}

async fn recover_image_uploads_internal(
    pool: &sqlx::SqlitePool,
    mutations: &std::sync::Arc<dyn crate::mutations::MutationService>,
    include_fresh: bool,
) -> usize {
    if let Err(error) = ensure_image_upload_recovery_schema(pool).await {
        tracing::warn!(?error, "failed to ensure image upload recovery schema");
        return 0;
    }
    let now = chv_common::now_unix_ms();
    prune_terminal_image_upload_recovery(pool, now).await;
    let rows = if include_fresh {
        sqlx::query_as::<_, ImageUploadRecoveryRow>(
            "SELECT operation_id, image_id, node_id, requested_by, phase, lease_unix_ms \
             FROM image_upload_recovery \
             WHERE phase != 'released' ORDER BY updated_unix_ms ASC LIMIT ?",
        )
        .bind(IMAGE_UPLOAD_RECOVERY_BATCH_LIMIT)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query_as::<_, ImageUploadRecoveryRow>(
            "SELECT operation_id, image_id, node_id, requested_by, phase, lease_unix_ms \
             FROM image_upload_recovery \
             WHERE phase != 'released' AND lease_unix_ms <= ? \
             ORDER BY updated_unix_ms ASC LIMIT ?",
        )
        .bind(now)
        .bind(IMAGE_UPLOAD_RECOVERY_BATCH_LIMIT)
        .fetch_all(pool)
        .await
    };
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(?error, "failed to query image upload recovery rows");
            return 0;
        }
    };
    let mut processed = 0usize;
    for row in rows {
        if upload_operation_is_active(&row.operation_id) {
            continue;
        }
        let owner = chv_common::gen_resource_id();
        let generation = if include_fresh {
            sqlx::query_scalar::<_, i64>(
                "UPDATE image_upload_recovery \
                 SET lease_unix_ms = ?, lease_owner = ?, \
                     lease_generation = lease_generation + 1, updated_unix_ms = ? \
                 WHERE operation_id = ? AND phase = ? AND phase != 'released' \
                 RETURNING lease_generation",
            )
            .bind(now + IMAGE_UPLOAD_RECOVERY_LEASE_MS)
            .bind(&owner)
            .bind(now)
            .bind(&row.operation_id)
            .bind(&row.phase)
            .fetch_optional(pool)
            .await
        } else {
            sqlx::query_scalar::<_, i64>(
                "UPDATE image_upload_recovery \
                 SET lease_unix_ms = ?, lease_owner = ?, \
                     lease_generation = lease_generation + 1, updated_unix_ms = ? \
                 WHERE operation_id = ? AND phase = ? AND lease_unix_ms <= ? \
                 RETURNING lease_generation",
            )
            .bind(now + IMAGE_UPLOAD_RECOVERY_LEASE_MS)
            .bind(&owner)
            .bind(now)
            .bind(&row.operation_id)
            .bind(&row.phase)
            .bind(now)
            .fetch_optional(pool)
            .await
        };
        let lease = match generation {
            Ok(Some(generation)) => ImageRecoveryLease { owner, generation },
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(
                    operation_id = %row.operation_id,
                    ?error,
                    "failed to acquire image upload recovery lease"
                );
                continue;
            }
        };
        match process_upload_recovery_row(pool, mutations, &row, &lease).await {
            Ok(()) => processed += 1,
            Err(error) => {
                tracing::warn!(
                    operation_id = %row.operation_id,
                    image_id = %row.image_id,
                    phase = %row.phase,
                    ?error,
                    "image upload recovery attempt failed; retry remains durable"
                );
                let _ = sqlx::query(
                    "UPDATE image_upload_recovery SET lease_unix_ms = ? \
                     WHERE operation_id = ? AND lease_owner = ? AND lease_generation = ? \
                       AND phase != 'released'",
                )
                .bind(now)
                .bind(&row.operation_id)
                .bind(&lease.owner)
                .bind(lease.generation)
                .execute(pool)
                .await;
            }
        }
    }
    processed
}

pub async fn recover_upload_operation_by_id(
    pool: &sqlx::SqlitePool,
    mutations: &std::sync::Arc<dyn crate::mutations::MutationService>,
    operation_id: &str,
) -> Result<(), BffError> {
    ensure_image_upload_recovery_schema(pool).await?;
    if upload_operation_is_active(operation_id) {
        return Ok(());
    }
    let row = sqlx::query_as::<_, ImageUploadRecoveryRow>(
        "SELECT operation_id, image_id, node_id, requested_by, phase, lease_unix_ms \
         FROM image_upload_recovery WHERE operation_id = ?",
    )
    .bind(operation_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| BffError::Internal(format!("failed to load upload recovery row: {error}")))?;
    let Some(row) = row else {
        return Ok(());
    };
    if row.phase == "released" {
        return Ok(());
    }
    let now = chv_common::now_unix_ms();
    // Respect the existing lease: another live worker/handler still owns the
    // row until its lease expires. An actively-held token must never be stolen
    // by a by-id replay/cleanup call.
    if row.lease_unix_ms > now {
        return Ok(());
    }
    let owner = chv_common::gen_resource_id();
    let generation = sqlx::query_scalar::<_, i64>(
        "UPDATE image_upload_recovery \
         SET lease_unix_ms = ?, lease_owner = ?, lease_generation = lease_generation + 1, \
             updated_unix_ms = ? \
         WHERE operation_id = ? AND phase = ? AND lease_unix_ms <= ? \
         RETURNING lease_generation",
    )
    .bind(now + IMAGE_UPLOAD_RECOVERY_LEASE_MS)
    .bind(&owner)
    .bind(now)
    .bind(&row.operation_id)
    .bind(&row.phase)
    .bind(now)
    .fetch_optional(pool)
    .await
    .map_err(|error| BffError::Internal(format!("failed to lease upload recovery row: {error}")))?;
    let Some(generation) = generation else {
        return Ok(());
    };
    let lease = ImageRecoveryLease { owner, generation };
    if let Err(error) = process_upload_recovery_row(pool, mutations, &row, &lease).await {
        let _ = sqlx::query(
            "UPDATE image_upload_recovery SET lease_unix_ms = ? \
             WHERE operation_id = ? AND lease_owner = ? AND lease_generation = ? \
               AND phase != 'released'",
        )
        .bind(now)
        .bind(operation_id)
        .bind(&lease.owner)
        .bind(lease.generation)
        .execute(pool)
        .await;
        return Err(error);
    }
    Ok(())
}

/// #1208: periodic stale upload recovery: retries durable cleanup/release for
/// timed-out or delegated rows whose lease has expired.
pub async fn recover_stale_image_uploads(state: &AppState) -> usize {
    recover_image_uploads_internal(&state.pool, &state.mutations, false).await
}

/// #1208: startup recovery may process every non-released row because no
/// in-process upload from a previous process can still own it.
pub async fn recover_image_uploads_on_startup(state: &AppState) -> usize {
    recover_image_uploads_internal(&state.pool, &state.mutations, true).await
}

pub async fn upload_image(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let idempotency_header = idempotency_header_key(&headers)?;

    let mut name: Option<String> = None;
    let mut node_id: Option<String> = None;
    let mut expected_size_bytes: Option<String> = None;
    let mut format: Option<String> = None;
    let mut expected_sha256: Option<String> = None;
    let mut checksum: Option<String> = None;
    let mut os: Option<String> = None;
    let mut architecture: Option<String> = None;
    let mut idempotency_key_field: Option<String> = None;

    loop {
        let next_field = tokio::time::timeout(IMAGE_UPLOAD_IDLE_TIMEOUT, multipart.next_field())
            .await
            .map_err(|_| BffError::ClusterApi {
                status: 408,
                code: "UPLOAD_CANCELLED".to_string(),
                message: "timed out waiting for multipart metadata".to_string(),
            })?
            .map_err(|error| BffError::BadRequest(format!("multipart error: {error}")))?;
        let Some(mut field) = next_field else {
            return Err(BffError::BadRequest(
                "missing file field; metadata fields must precede the file".into(),
            ));
        };
        let field_name = field.name().unwrap_or("").to_string();
        if field_name != "file" {
            let target = match field_name.as_str() {
                "name" => &mut name,
                "node_id" => &mut node_id,
                "expected_size_bytes" => &mut expected_size_bytes,
                "format" => &mut format,
                "expected_sha256" | "sha256" => &mut expected_sha256,
                "checksum" => &mut checksum,
                "os" => &mut os,
                "architecture" => &mut architecture,
                "idempotency_key" => &mut idempotency_key_field,
                _ => {
                    drain_ignored_multipart_field(&mut field).await?;
                    continue;
                }
            };
            if target.is_some() {
                return Err(BffError::BadRequest(format!(
                    "duplicate multipart field '{field_name}'"
                )));
            }
            let value = read_bounded_multipart_text(
                &mut field,
                MAX_UPLOAD_METADATA_FIELD_BYTES,
                &field_name,
            )
            .await?;
            *target = Some(value);
            continue;
        }

        // The file field begins here: all required metadata must already be
        // present and valid, because later metadata fields are refused.
        let meta = validate_upload_meta(
            name.take(),
            node_id.take(),
            expected_size_bytes.take(),
            format.take(),
            expected_sha256.take(),
            checksum.take(),
            os.take(),
            architecture.take(),
        )?;
        let idempotency_key = resolve_image_idempotency_key(
            idempotency_header.clone(),
            idempotency_key_field.take(),
        )?;
        let upload_fingerprint = image_upload_request_fingerprint(&meta);
        let idempotency_store_key = idempotency_key
            .as_deref()
            .map(|key| format!("{IMAGE_UPLOAD_IDEMPOTENCY_PREFIX}{key}"));
        if let Some(store_key) = idempotency_store_key.as_deref() {
            let mut conn = state.pool.acquire().await.map_err(|error| {
                BffError::Internal(format!("failed to acquire db connection: {error}"))
            })?;
            if let Some(record) = find_image_operation(&mut conn, store_key).await? {
                drop(conn);
                return replay_image_upload_operation(
                    &state,
                    &record,
                    &upload_fingerprint,
                    idempotency_key.as_deref().unwrap_or_default(),
                )
                .await;
            }
        }

        // Refuse an unknown/removed node before streaming bytes.
        let node_row: Option<Option<String>> =
            sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = ?")
                .bind(&meta.node_id)
                .fetch_optional(&state.pool)
                .await
                .map_err(|error| {
                    BffError::Internal(format!("failed to check upload node: {error}"))
                })?;
        match node_row {
            Some(None) => {}
            Some(Some(_)) | None => {
                return Err(BffError::ClusterApi {
                    status: 404,
                    code: "NODE_NOT_FOUND".to_string(),
                    message: format!("node '{}' was not found or has been removed", meta.node_id),
                });
            }
        }

        let image_id = chv_common::gen_resource_id();
        let operation_id = chv_common::gen_resource_id();
        ticket.set_resource(Some("image"), Some(&image_id));
        ticket.set_operation_id(&operation_id);

        let spec = crate::mutations::ImageUploadSpec {
            image_id: image_id.clone(),
            operation_id: operation_id.clone(),
            node_id: meta.node_id.clone(),
            format: meta.format.clone(),
            expected_size_bytes: meta.expected_size_bytes,
            expected_sha256: meta.expected_sha256.clone(),
            requested_by: claims.sub.clone(),
        };
        let (tx, rx) =
            tokio::sync::mpsc::channel::<Result<crate::mutations::ImageUploadChunk, String>>(4);
        ensure_image_upload_recovery_schema(&state.pool).await?;
        // Register the in-process active marker before the durable row becomes
        // visible so no concurrent startup/replay sweep can adopt it in the
        // gap between INSERT and handler ownership.
        let active_registration = ActiveUploadRegistration::register(&operation_id);
        let upload_lease = record_upload_recovery_row(
            &state.pool,
            &operation_id,
            &image_id,
            &meta.node_id,
            idempotency_store_key.as_deref(),
            &claims.sub,
            meta.expected_size_bytes,
        )
        .await?;
        let heartbeat = spawn_upload_recovery_heartbeat(
            state.pool.clone(),
            operation_id.clone(),
            upload_lease.clone(),
        );
        let mutations = state.mutations.clone();
        let ticket_owned = ticket.as_ref().cloned();
        let mut upload_guard = UploadTaskGuard::new(
            tokio::spawn(async move {
                mutations
                    .upload_image(spec, rx, ticket_owned.as_ref())
                    .await
            }),
            heartbeat,
            UploadReclaimContext {
                mutations: state.mutations.clone(),
                pool: state.pool.clone(),
                operation_id: operation_id.clone(),
                image_id: image_id.clone(),
                node_id: meta.node_id.clone(),
                requested_by: claims.sub.clone(),
                lease: upload_lease.clone(),
            },
            active_registration,
        );

        let mut total: u64 = 0;
        let mut send_closed = false;
        loop {
            let next_chunk = tokio::time::timeout(IMAGE_UPLOAD_IDLE_TIMEOUT, field.chunk())
                .await
                .map_err(|_| BffError::ClusterApi {
                    status: 408,
                    code: "UPLOAD_CANCELLED".to_string(),
                    message: "timed out waiting for image bytes".to_string(),
                })?
                .map_err(|error| {
                    BffError::BadRequest(format!("multipart file stream error: {error}"))
                })?;
            let Some(chunk) = next_chunk else { break };
            if chunk.is_empty() {
                continue;
            }
            let new_total = total
                .checked_add(chunk.len() as u64)
                .ok_or_else(|| BffError::BadRequest("image upload size overflow".into()))?;
            if new_total > meta.expected_size_bytes {
                return Err(BffError::ClusterApi {
                    status: 422,
                    code: "IMAGE_SIZE_MISMATCH".to_string(),
                    message: format!(
                        "upload exceeded expected_size_bytes {} (got {new_total})",
                        meta.expected_size_bytes
                    ),
                });
            }
            total = new_total;
            for part in chunk.chunks(IMAGE_UPLOAD_SEND_CHUNK_BYTES) {
                let send = tokio::time::timeout(
                    IMAGE_UPLOAD_IDLE_TIMEOUT,
                    tx.send(Ok(crate::mutations::ImageUploadChunk::Data(part.to_vec()))),
                )
                .await;
                match send {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => {
                        send_closed = true;
                        break;
                    }
                    Err(_) => {
                        return Err(BffError::ClusterApi {
                            status: 408,
                            code: "UPLOAD_CANCELLED".to_string(),
                            message: "timed out forwarding image bytes to the control plane"
                                .to_string(),
                        });
                    }
                }
            }
            if send_closed {
                break;
            }
        }
        drop(field);

        if send_closed {
            drop(tx);
            return match upload_guard.finish().await {
                Err(error) => Err(error),
                Ok(_) => Err(reconcile_failed_image_upload(
                    &mut upload_guard,
                    BffError::Internal(
                        "control plane closed the image upload stream before completion"
                            .to_string(),
                    ),
                )
                .await),
            };
        }

        // Metadata after the file field is refused before finish is sent, so
        // the upload is cancelled and no artifact is published.
        let trailing = tokio::time::timeout(IMAGE_UPLOAD_IDLE_TIMEOUT, multipart.next_field())
            .await
            .map_err(|_| BffError::ClusterApi {
                status: 408,
                code: "UPLOAD_CANCELLED".to_string(),
                message: "timed out waiting for multipart end".to_string(),
            })?
            .map_err(|error| BffError::BadRequest(format!("multipart error: {error}")))?;
        if trailing.is_some() {
            return Err(BffError::BadRequest(
                "multipart fields after the file field are not allowed".into(),
            ));
        }

        if total != meta.expected_size_bytes {
            return Err(BffError::ClusterApi {
                status: 422,
                code: "IMAGE_SIZE_MISMATCH".to_string(),
                message: format!(
                    "uploaded {total} bytes but expected_size_bytes is {}",
                    meta.expected_size_bytes
                ),
            });
        }
        tokio::time::timeout(
            IMAGE_UPLOAD_IDLE_TIMEOUT,
            tx.send(Ok(crate::mutations::ImageUploadChunk::Finish {
                total_size_bytes: total,
            })),
        )
        .await
        .map_err(|_| BffError::ClusterApi {
            status: 408,
            code: "UPLOAD_CANCELLED".to_string(),
            message: "timed out finishing image upload".to_string(),
        })?
        .map_err(|_| BffError::Internal("image upload stream closed before finish".to_string()))?;
        drop(tx);
        let result = upload_guard.finish().await?;
        if let Err(error) = validate_upload_result(
            &result,
            &image_id,
            &meta.node_id,
            meta.expected_size_bytes,
            meta.expected_sha256.as_deref(),
        ) {
            return Err(reconcile_failed_image_upload(&mut upload_guard, error).await);
        }
        let size_bytes = match i64::try_from(result.size_bytes) {
            Ok(size) => size,
            Err(_) => {
                return Err(reconcile_failed_image_upload(
                    &mut upload_guard,
                    BffError::Internal("uploaded image size does not fit in storage".to_string()),
                )
                .await)
            }
        };

        enum UploadCommitOutcome {
            Committed,
            Replay(ImageOperationRow),
        }
        let commit_result: Result<UploadCommitOutcome, BffError> = async {
            let mut tx_db = state
                .pool
                .begin_with("BEGIN IMMEDIATE;")
                .await
                .map_err(|error| {
                    BffError::Internal(format!(
                        "failed to begin image commit transaction: {error}"
                    ))
                })?;
            if let Some(store_key) = idempotency_store_key.as_deref() {
                if let Some(record) = find_image_operation(&mut tx_db, store_key).await? {
                    // A concurrent request with the same idempotency key
                    // committed first; roll back this new artifact's metadata
                    // and reclaim its artifact before replaying.
                    return Ok(UploadCommitOutcome::Replay(record));
                }
            }
            let node_removed: Option<Option<String>> =
                sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = ?")
                    .bind(&meta.node_id)
                    .fetch_optional(&mut *tx_db)
                    .await
                    .map_err(|error| {
                        BffError::Internal(format!("failed to re-check upload node: {error}"))
                    })?;
            if !matches!(node_removed, Some(None)) {
                return Err(BffError::ClusterApi {
                    status: 404,
                    code: "NODE_NOT_FOUND".to_string(),
                    message: format!(
                        "node '{}' was removed before the image upload committed",
                        meta.node_id
                    ),
                });
            }
            sqlx::query(
                r#"INSERT INTO images
                   (image_id, display_name, image_type, format, size_bytes, checksum, source_url, os, version, status, node_id, created_at, updated_at)
                   VALUES (?, ?, 'disk', ?, ?, ?, ?, ?, ?, 'available', ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
            )
            .bind(&image_id)
            .bind(&meta.name)
            .bind(&result.format)
            .bind(size_bytes)
            .bind(&result.sha256)
            .bind(&result.absolute_path)
            .bind(&meta.os)
            .bind(&meta.architecture)
            .bind(&meta.node_id)
            .execute(&mut *tx_db)
            .await
            .map_err(|error| BffError::Internal(format!("failed to insert image row: {error}")))?;
            if let Some(store_key) = idempotency_store_key.as_deref() {
                sqlx::query(
                    "INSERT INTO operations \
                     (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
                      status, requested_by, correlation_id, requested_at, created_at, updated_at, \
                      completed_at) \
                     VALUES (?, ?, 'image', ?, 'ImageUpload', 'Succeeded', ?, ?, \
                             strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                             strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
                )
                .bind(&operation_id)
                .bind(store_key)
                .bind(&image_id)
                .bind(&claims.sub)
                .bind(&upload_fingerprint)
                .execute(&mut *tx_db)
                .await
                .map_err(|error| {
                    BffError::Internal(format!(
                        "failed to record image upload idempotency operation: {error}"
                    ))
                })?;
            }
            let now = chv_common::now_unix_ms();
            let recovery_updated = sqlx::query(
                "UPDATE image_upload_recovery \
                 SET phase = 'committed', last_error = NULL, lease_unix_ms = ?, updated_unix_ms = ? \
                 WHERE operation_id = ? AND phase = 'uploading' \
                   AND lease_owner = ? AND lease_generation = ?",
            )
            .bind(now)
            .bind(now)
            .bind(&operation_id)
            .bind(&upload_lease.owner)
            .bind(upload_lease.generation)
            .execute(&mut *tx_db)
            .await
            .map_err(|error| {
                BffError::Internal(format!(
                    "failed to record committed image upload recovery state: {error}"
                ))
            })?;
            if recovery_updated.rows_affected() != 1 {
                return Err(BffError::Internal(
                    "image upload recovery claim disappeared before metadata commit".to_string(),
                ));
            }
            commit_adopted_mutation(tx_db, ticket.as_ref()).await?;
            Ok(UploadCommitOutcome::Committed)
        }
        .await;
        match commit_result {
            Ok(UploadCommitOutcome::Committed) => {}
            Ok(UploadCommitOutcome::Replay(record)) => {
                let confirmed = cleanup_and_release_upload_durable(
                    &state.pool,
                    &state.mutations,
                    &image_id,
                    &meta.node_id,
                    &operation_id,
                    &claims.sub,
                    &upload_lease,
                )
                .await;
                upload_guard.note_failure_reconciled(confirmed);
                return replay_image_upload_operation(
                    &state,
                    &record,
                    &upload_fingerprint,
                    idempotency_key.as_deref().unwrap_or_default(),
                )
                .await;
            }
            Err(error) => {
                return Err(reconcile_failed_image_upload(&mut upload_guard, error).await);
            }
        }
        upload_guard.metadata_committed();
        match state.mutations.release_image_upload(&operation_id).await {
            Ok(()) => {
                if let Err(error) =
                    mark_upload_released(&state.pool, &operation_id, &upload_lease).await
                {
                    tracing::warn!(
                        %image_id,
                        %operation_id,
                        ?error,
                        "released upload reservation but failed to mark recovery row released"
                    );
                }
            }
            Err(error) => {
                // Durable phase `committed` + expired lease lets the recovery
                // worker retry release; never silently leak the reservation.
                record_upload_release_error(
                    &state.pool,
                    &operation_id,
                    "committed",
                    &upload_lease,
                    &error,
                )
                .await;
                tracing::warn!(
                    %image_id,
                    %operation_id,
                    ?error,
                    "image metadata committed but failed to release upload reservation; durable retry retained"
                );
            }
        }
        state.cache.invalidate("overview").await;
        return Ok(Json(json!({
            "image_id": image_id,
            "name": meta.name,
            "node_id": meta.node_id,
            "format": result.format,
            "size_bytes": result.size_bytes,
            "checksum": result.sha256,
            "source_url": result.absolute_path,
            "status": "available",
            "os": meta.os,
            "architecture": meta.architecture,
            "replayed": result.replayed,
            "operation_id": operation_id,
            "idempotency_key": idempotency_key,
        })));
    }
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
    status: String,
}

#[derive(Debug, sqlx::FromRow)]
struct ExistingBootSetRow {
    boot_set_digest: String,
    kernel_release: String,
    initramfs_digest: Option<String>,
}

fn prepare_image_status_error(image_id: &str, status: Option<&str>) -> Option<BffError> {
    match status
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("deleted") => Some(BffError::NotFound(format!("image {image_id} not found"))),
        Some("deleting") => Some(BffError::ClusterApi {
            status: 409,
            code: "IMAGE_DELETE_IN_PROGRESS".to_string(),
            message: format!("image {image_id} is being deleted"),
        }),
        _ => None,
    }
}

/// Re-read the image status inside the finalize transaction so a delete claim
/// committed after the handler's initial lookup cannot be raced into writing a
/// boot set or marking a deleting/deleted image boot-capable.
async fn revalidate_prepare_image_active(
    conn: &mut sqlx::SqliteConnection,
    image_id: &str,
) -> Result<(), BffError> {
    let status: Option<String> = sqlx::query_scalar("SELECT status FROM images WHERE image_id = ?")
        .bind(image_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| BffError::Internal(format!("failed to revalidate image status: {e}")))?;
    if let Some(err) = prepare_image_status_error(image_id, status.as_deref()) {
        return Err(err);
    }
    Ok(())
}

async fn finalize_prepare_image_boot_existing(
    pool: &sqlx::SqlitePool,
    cache: &crate::BffCache,
    ticket: &AuditTicket,
    image_id: &str,
    source_digest: &str,
    existing: &ExistingBootSetRow,
    target_arch: &str,
) -> Result<Json<Value>, BffError> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {e}")))?;
    revalidate_prepare_image_active(&mut tx, image_id).await?;
    sqlx::query(
        "UPDATE images SET boot_direct_kernel_capable = 1, \
         checksum = CASE WHEN checksum IS NULL OR TRIM(checksum) = '' THEN ? ELSE checksum END, \
         updated_at = datetime('now') WHERE image_id = ?",
    )
    .bind(source_digest)
    .bind(image_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to update image capability: {e}")))?;
    ticket.set_resource(Some("image"), Some(image_id));
    crate::audit::commit_adopted_mutation(tx, ticket.as_ref()).await?;
    cache.invalidate("overview").await;
    Ok(Json(json!({
        "image_id": image_id,
        "boot_mode": "direct_kernel",
        "boot_set_digest": existing.boot_set_digest,
        "kernel_release": existing.kernel_release,
        "architecture": target_arch,
        "initramfs_present": existing.initramfs_digest.is_some(),
        "created": false,
    })))
}

#[allow(clippy::too_many_arguments)]
async fn finalize_prepare_image_boot_new(
    pool: &sqlx::SqlitePool,
    cache: &crate::BffCache,
    ticket: &AuditTicket,
    image_id: &str,
    source_digest: &str,
    boot_set_digest: &str,
    target_arch: &str,
    kernel_release: &str,
    kernel_digest: &str,
    initramfs_digest: Option<&str>,
) -> Result<Json<Value>, BffError> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {e}")))?;
    revalidate_prepare_image_active(&mut tx, image_id).await?;
    let inserted = sqlx::query(
        r#"
        INSERT OR IGNORE INTO image_boot_sets
            (image_id, boot_set_digest, architecture, kernel_release,
             source_image_digest, kernel_digest, initramfs_digest, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(image_id)
    .bind(boot_set_digest)
    .bind(target_arch)
    .bind(kernel_release)
    .bind(source_digest)
    .bind(kernel_digest)
    .bind(initramfs_digest)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to store image boot set: {e}")))?;
    sqlx::query(
        "UPDATE images SET boot_direct_kernel_capable = 1, \
         checksum = CASE WHEN checksum IS NULL OR TRIM(checksum) = '' THEN ? ELSE checksum END, \
         updated_at = datetime('now') WHERE image_id = ?",
    )
    .bind(source_digest)
    .bind(image_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to update image capability: {e}")))?;
    ticket.set_resource(Some("image"), Some(image_id));
    crate::audit::commit_adopted_mutation(tx, ticket.as_ref()).await?;
    cache.invalidate("overview").await;
    Ok(Json(json!({
        "image_id": image_id,
        "boot_mode": "direct_kernel",
        "boot_set_digest": boot_set_digest,
        "kernel_release": kernel_release,
        "architecture": target_arch,
        "initramfs_present": initramfs_digest.is_some(),
        "created": inserted.rows_affected() > 0,
    })))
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
        "SELECT image_id, source_url, format, version, checksum, status FROM images WHERE image_id = ? AND status != 'deleted'",
    )
    .bind(image_ref)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to look up image: {e}")))?;
    let image = match image {
        Some(row) => row,
        None => sqlx::query_as::<_, ImagePrepareRow>(
            "SELECT image_id, source_url, format, version, checksum, status FROM images WHERE display_name = ? AND status != 'deleted' ORDER BY created_at DESC, rowid DESC LIMIT 1",
        )
        .bind(image_ref)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up image by name: {e}")))?
        .ok_or_else(|| BffError::NotFound(format!("image {image_ref} not found")))?,
    };
    if let Some(err) = prepare_image_status_error(&image.image_id, Some(&image.status)) {
        return Err(err);
    }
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
                return finalize_prepare_image_boot_existing(
                    &state.pool,
                    &state.cache,
                    &ticket,
                    &image.image_id,
                    &source_digest,
                    &existing,
                    &target_arch,
                )
                .await;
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
    finalize_prepare_image_boot_new(
        &state.pool,
        &state.cache,
        &ticket,
        &image.image_id,
        &source_digest,
        &set_ref.digest,
        &target_arch,
        &kernel_release,
        &kernel_ref.digest,
        initramfs_digest.as_deref(),
    )
    .await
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
    node_id: Option<String>,
    checksum: Option<String>,
    source_url: Option<String>,
    format: String,
    size_bytes: Option<i64>,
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

    async fn prepare_race_pool() -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        chv_controlplane_store::run_migrations(&pool, None)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO images (image_id, display_name, format, source_url, version, status) \
             VALUES ('img-race', 'img-race', 'raw', '/tmp/source.raw', ?, 'available')",
        )
        .bind(std::env::consts::ARCH)
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    fn expect_delete_in_progress(err: BffError) {
        match err {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!(status, 409);
                assert_eq!(code, "IMAGE_DELETE_IN_PROGRESS");
            }
            other => panic!("expected IMAGE_DELETE_IN_PROGRESS, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn prepare_boot_existing_boot_set_fast_path_rejects_race_with_delete_claim() {
        let pool = prepare_race_pool().await;
        // Initial lookup observed `available`.
        let initial_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-race'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(initial_status, "available");
        // A concurrent delete claims the image between lookup and finalization.
        sqlx::query("UPDATE images SET status = 'deleting' WHERE image_id = 'img-race'")
            .execute(&pool)
            .await
            .unwrap();

        let cache = crate::BffCache::new(5);
        let ticket = super::AuditTicket::default();
        let existing = super::ExistingBootSetRow {
            boot_set_digest: "sha256:existing".to_string(),
            kernel_release: "6.8.0-test".to_string(),
            initramfs_digest: None,
        };
        let err = super::finalize_prepare_image_boot_existing(
            &pool,
            &cache,
            &ticket,
            "img-race",
            "sha256:source",
            &existing,
            std::env::consts::ARCH,
        )
        .await
        .unwrap_err();
        expect_delete_in_progress(err);
        let (status, capability, checksum): (String, i64, Option<String>) = sqlx::query_as(
            "SELECT status, boot_direct_kernel_capable, checksum FROM images WHERE image_id = 'img-race'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "deleting");
        assert_eq!(capability, 0);
        assert_eq!(checksum, None);
    }

    #[tokio::test]
    async fn prepare_boot_new_boot_set_path_rejects_race_with_delete_claim() {
        let pool = prepare_race_pool().await;
        let initial_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-race'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(initial_status, "available");
        sqlx::query("UPDATE images SET status = 'deleting' WHERE image_id = 'img-race'")
            .execute(&pool)
            .await
            .unwrap();

        let cache = crate::BffCache::new(5);
        let ticket = super::AuditTicket::default();
        let err = super::finalize_prepare_image_boot_new(
            &pool,
            &cache,
            &ticket,
            "img-race",
            "sha256:source",
            "sha256:boot-set",
            std::env::consts::ARCH,
            "6.8.0-test",
            "sha256:kernel",
            None,
        )
        .await
        .unwrap_err();
        expect_delete_in_progress(err);
        let (status, capability, checksum): (String, i64, Option<String>) = sqlx::query_as(
            "SELECT status, boot_direct_kernel_capable, checksum FROM images WHERE image_id = 'img-race'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "deleting");
        assert_eq!(capability, 0);
        assert_eq!(checksum, None);
        let sets: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM image_boot_sets WHERE image_id = 'img-race'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(sets, 0);
    }
}

#[cfg(test)]
mod image_recovery_fencing_tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn test_pool() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("connect in-memory sqlite");
        chv_controlplane_store::run_migrations(&pool, None)
            .await
            .expect("run migrations");
        ensure_image_recovery_schema(&pool)
            .await
            .expect("ensure image recovery schema");
        pool
    }

    async fn seed_deleting_image(pool: &sqlx::SqlitePool, image_id: &str, display_name: &str) {
        let _ = sqlx::query(
            "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) \
             VALUES ('n-1', 'host-n-1', 'n-1')",
        )
        .execute(pool)
        .await
        .expect("seed node");
        sqlx::query(
            "INSERT INTO images \
             (image_id, display_name, image_type, format, size_bytes, checksum, source_url, \
              os, version, usage_count, status, node_id, created_at, updated_at) \
             VALUES (?, ?, 'disk', 'qcow2', 32, ?, NULL, '', '', 0, 'deleting', 'n-1', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(image_id)
        .bind(display_name)
        .bind(format!("sha256:{}", "a".repeat(64)))
        .execute(pool)
        .await
        .expect("seed deleting image");
    }

    #[tokio::test]
    async fn stale_upload_lease_cannot_transition_complete_or_record_error() {
        let pool = test_pool().await;
        let now = chv_common::now_unix_ms();
        let live = ImageRecoveryLease {
            owner: "owner-live".to_string(),
            generation: 5,
        };
        let stale = ImageRecoveryLease {
            owner: "owner-stale".to_string(),
            generation: 4,
        };
        for (operation_id, phase) in [
            ("op-stale-upload", "uploading"),
            ("op-stale-release", "committed"),
        ] {
            sqlx::query(
                "INSERT INTO image_upload_recovery \
                 (operation_id, image_id, node_id, idempotency_store_key, requested_by, \
                  expected_size_bytes, phase, last_error, lease_unix_ms, lease_owner, \
                  lease_generation, created_unix_ms, updated_unix_ms) \
                 VALUES (?, 'img-stale', 'n-1', NULL, 'u-op', 32, ?, NULL, 0, \
                         'owner-live', 5, ?, ?)",
            )
            .bind(operation_id)
            .bind(phase)
            .bind(now)
            .bind(now)
            .execute(&pool)
            .await
            .expect("seed upload recovery row");
        }

        mark_upload_cleanup_pending(&pool, "op-stale-upload", &stale, "stale error")
            .await
            .expect("stale cleanup transition is a no-op");
        let (phase, last_error, owner, generation): (String, Option<String>, Option<String>, i64) =
            sqlx::query_as(
                "SELECT phase, last_error, lease_owner, lease_generation \
                 FROM image_upload_recovery WHERE operation_id = 'op-stale-upload'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            (
                phase.as_str(),
                last_error.as_deref(),
                owner.as_deref(),
                generation
            ),
            ("uploading", None, Some("owner-live"), 5)
        );

        mark_upload_released(&pool, "op-stale-release", &stale)
            .await
            .expect("stale release is a no-op");
        record_upload_release_error(
            &pool,
            "op-stale-release",
            "committed",
            &stale,
            &BffError::Internal("stale release error".into()),
        )
        .await;
        let (phase, last_error, owner, generation): (String, Option<String>, Option<String>, i64) =
            sqlx::query_as(
                "SELECT phase, last_error, lease_owner, lease_generation \
                 FROM image_upload_recovery WHERE operation_id = 'op-stale-release'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            (
                phase.as_str(),
                last_error.as_deref(),
                owner.as_deref(),
                generation
            ),
            ("committed", None, Some("owner-live"), 5)
        );

        mark_upload_cleanup_pending(&pool, "op-stale-upload", &live, "live error")
            .await
            .expect("current lease may transition");
        mark_upload_released(&pool, "op-stale-release", &live)
            .await
            .expect("current lease may release");
        let phase: String = sqlx::query_scalar(
            "SELECT phase FROM image_upload_recovery WHERE operation_id = 'op-stale-upload'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(phase, "cleanup_pending");
        let (phase, owner): (String, Option<String>) = sqlx::query_as(
            "SELECT phase, lease_owner FROM image_upload_recovery \
             WHERE operation_id = 'op-stale-release'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((phase.as_str(), owner.as_deref()), ("released", None));
    }

    #[tokio::test]
    async fn stale_delete_lease_cannot_rollback_finalize_attention_or_record_error() {
        let pool = test_pool().await;
        let now = chv_common::now_unix_ms();
        seed_deleting_image(&pool, "img-delete-stale", "stale-delete").await;
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              requested_by, correlation_id, requested_at, created_at, updated_at) \
             VALUES ('op-delete-stale', 'image-delete:stale-key', 'image', \
                     'img-delete-stale', 'ImageDelete', 'Running', 'u-op', \
                     'img-delete-stale', strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .execute(&pool)
        .await
        .expect("seed delete operation");
        sqlx::query(
            "INSERT INTO image_delete_recovery \
             (operation_id, idempotency_store_key, image_id, node_id, source_url, display_name, \
              requested_by, previous_status, phase, artifact_deleted, artifact_existed, \
              artifact_replayed, artifact_path, last_error, lease_unix_ms, lease_owner, \
              lease_generation, created_unix_ms, updated_unix_ms) \
             VALUES ('op-delete-stale', 'image-delete:stale-key', 'img-delete-stale', 'n-1', \
                     NULL, 'stale-delete', 'u-op', 'available', 'finalize_pending', 1, 1, 0, \
                     '/old', NULL, 0, 'owner-live', 5, ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("seed delete recovery row");

        let live = ImageRecoveryLease {
            owner: "owner-live".to_string(),
            generation: 5,
        };
        let stale = ImageRecoveryLease {
            owner: "owner-stale".to_string(),
            generation: 4,
        };
        assert!(!rollback_image_delete_claim(
            &pool,
            "op-delete-stale",
            "img-delete-stale",
            "available",
            true,
            "finalize_pending",
            &stale,
        )
        .await
        .expect("stale rollback evaluates safely"));
        mark_image_delete_needs_attention(
            &pool,
            "op-delete-stale",
            &stale,
            &BffError::Internal("stale attention".into()),
        )
        .await
        .expect("stale attention is a no-op");
        record_image_delete_retry_error(
            &pool,
            "op-delete-stale",
            "finalize_pending",
            &stale,
            &BffError::Internal("stale retry".into()),
        )
        .await;
        let finalize_stale = ImageDeleteFinalize {
            operation_id: "op-delete-stale",
            idempotency_store_key: Some("image-delete:stale-key"),
            image_id: "img-delete-stale",
            node_id: Some("n-1"),
            source_url: None,
            display_name: Some("stale-delete"),
            requested_by: "u-op",
            artifact_deleted: true,
            artifact_existed: true,
            artifact_replayed: false,
            artifact_path: Some("/old"),
            lease: &stale,
        };
        let result = finalize_image_delete_metadata(&pool, None, true, &finalize_stale).await;
        assert!(
            matches!(result, Err(FinalizeImageDeleteError::Internal(_))),
            "stale finalize must fail and roll back"
        );
        let image_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-delete-stale'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(image_status, "deleting");
        let (phase, last_error, owner, generation): (String, Option<String>, Option<String>, i64) =
            sqlx::query_as(
                "SELECT phase, last_error, lease_owner, lease_generation \
                 FROM image_delete_recovery WHERE operation_id = 'op-delete-stale'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            (
                phase.as_str(),
                last_error.as_deref(),
                owner.as_deref(),
                generation
            ),
            ("finalize_pending", None, Some("owner-live"), 5)
        );
        let op_status: String = sqlx::query_scalar(
            "SELECT status FROM operations WHERE operation_id = 'op-delete-stale'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(op_status, "Running");
        let outbox_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(outbox_count, 0);

        let finalize_live = ImageDeleteFinalize {
            lease: &live,
            ..finalize_stale
        };
        finalize_image_delete_metadata(&pool, None, true, &finalize_live)
            .await
            .expect("current owner finalizes");
        let image_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-delete-stale'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(image_status, "deleted");
        let (phase, owner): (String, Option<String>) = sqlx::query_as(
            "SELECT phase, lease_owner FROM image_delete_recovery \
             WHERE operation_id = 'op-delete-stale'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((phase.as_str(), owner.as_deref()), ("completed", None));
        let op_status: String = sqlx::query_scalar(
            "SELECT status FROM operations WHERE operation_id = 'op-delete-stale'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(op_status, "Succeeded");
        let outbox_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(outbox_count, 1);
    }

    #[tokio::test]
    async fn rollback_vs_dispatch_race_requires_claimed_phase_and_owner_inside_tx() {
        let pool = test_pool().await;
        let now = chv_common::now_unix_ms();
        let future = now + 600_000;
        seed_deleting_image(&pool, "img-race-rollback", "race-rollback").await;
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              requested_by, correlation_id, requested_at, created_at, updated_at) \
             VALUES ('op-race-rollback', 'image-delete:race-rollback', 'image', \
                     'img-race-rollback', 'ImageDelete', 'Running', 'u-op', \
                     'img-race-rollback', strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .execute(&pool)
        .await
        .expect("seed race operation");
        sqlx::query(
            "INSERT INTO image_delete_recovery \
             (operation_id, idempotency_store_key, image_id, node_id, source_url, display_name, \
              requested_by, previous_status, phase, lease_unix_ms, lease_owner, lease_generation, \
              created_unix_ms, updated_unix_ms) \
             VALUES ('op-race-rollback', 'image-delete:race-rollback', 'img-race-rollback', \
                     'n-1', NULL, 'race-rollback', 'u-op', 'available', 'claimed', ?, \
                     'owner-initial', 0, ?, ?)",
        )
        .bind(future)
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("seed claimed recovery row");
        let initial = ImageRecoveryLease {
            owner: "owner-initial".to_string(),
            generation: 0,
        };

        // Simulate the handler crossing the durable dispatch boundary after a
        // recovery worker has already read the `claimed` snapshot: the phase
        // advances and the lease owner/generation advances atomically.
        let next_generation: i64 = sqlx::query_scalar(
            "UPDATE image_delete_recovery \
             SET phase = 'dispatched', lease_owner = 'owner-next', \
                 lease_generation = lease_generation + 1, lease_unix_ms = ?, \
                 updated_unix_ms = ? \
             WHERE operation_id = 'op-race-rollback' AND phase = 'claimed' \
             RETURNING lease_generation",
        )
        .bind(future)
        .bind(now)
        .fetch_one(&pool)
        .await
        .expect("dispatch transition");
        assert_eq!(next_generation, 1);
        let next = ImageRecoveryLease {
            owner: "owner-next".to_string(),
            generation: 1,
        };

        // A stale worker holding the old snapshot cannot roll back the row.
        assert!(!rollback_image_delete_claim(
            &pool,
            "op-race-rollback",
            "img-race-rollback",
            "available",
            true,
            "claimed",
            &initial,
        )
        .await
        .expect("stale rollback is a safe no-op"));
        // Even the current owner cannot rollback after the phase advanced: the
        // claimed-phase check runs inside the same BEGIN IMMEDIATE tx.
        assert!(!rollback_image_delete_claim(
            &pool,
            "op-race-rollback",
            "img-race-rollback",
            "available",
            true,
            "claimed",
            &next,
        )
        .await
        .expect("phase-mismatched rollback is a safe no-op"));
        let image_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-race-rollback'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(image_status, "deleting");
        let op_status: String = sqlx::query_scalar(
            "SELECT status FROM operations WHERE operation_id = 'op-race-rollback'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(op_status, "Running");
        let (phase, owner, generation): (String, Option<String>, i64) = sqlx::query_as(
            "SELECT phase, lease_owner, lease_generation \
             FROM image_delete_recovery WHERE operation_id = 'op-race-rollback'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            (phase.as_str(), owner.as_deref(), generation),
            ("dispatched", Some("owner-next"), 1)
        );

        // Only the exact current owner in the matching phase can roll back.
        assert!(rollback_image_delete_claim(
            &pool,
            "op-race-rollback",
            "img-race-rollback",
            "available",
            true,
            "dispatched",
            &next,
        )
        .await
        .expect("current owner rollback"));
        let image_status: String =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = 'img-race-rollback'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(image_status, "available");
        let recovery_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM image_delete_recovery WHERE operation_id = 'op-race-rollback'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(recovery_count, 0);
        let op_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_id = 'op-race-rollback'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(op_count, 0);
    }
}
