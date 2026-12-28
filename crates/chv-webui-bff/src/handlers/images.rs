use axum::{
    extract::{Multipart, State},
    http::HeaderMap,
    response::Json,
};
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
            boot_direct_kernel_capable,
            node_id,
            checksum,
            source_url,
            format,
            size_bytes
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

async fn rollback_image_delete_claim(
    state: &AppState,
    image_id: &str,
    previous_status: &str,
    operation_id: &str,
    had_idempotency_claim: bool,
) {
    let rollback = async {
        let mut tx = state
            .pool
            .begin_with("BEGIN IMMEDIATE;")
            .await
            .map_err(|error| BffError::Internal(format!("begin cleanup tx: {error}")))?;
        sqlx::query(
            "UPDATE images SET status = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             WHERE image_id = ? AND status = 'deleting'",
        )
        .bind(previous_status)
        .bind(image_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| BffError::Internal(format!("restore image status: {error}")))?;
        if had_idempotency_claim {
            sqlx::query("DELETE FROM operations WHERE operation_id = ? AND status = 'Running'")
                .bind(operation_id)
                .execute(&mut *tx)
                .await
                .map_err(|error| BffError::Internal(format!("remove delete claim: {error}")))?;
        }
        tx.commit()
            .await
            .map_err(|error| BffError::Internal(format!("commit cleanup tx: {error}")))
    }
    .await;
    if let Err(error) = rollback {
        tracing::warn!(%image_id, %operation_id, ?error, "failed to roll back image delete claim");
    }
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

    // Claim the image for deletion in a short write transaction: re-check
    // references, mark status='deleting' so VM/template create transactions
    // refuse it, and record a durable Running idempotency row when a caller
    // key was supplied. The SQLite write lock is released before the CP RPC.
    let (node_id, source_url, display_name, uploaded_node_id, previous_status) = {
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
        tx.commit()
            .await
            .map_err(|e| BffError::Internal(format!("failed to commit image delete claim: {e}")))?;
        (
            node_id,
            source_url,
            display_name,
            uploaded_node_id,
            previous_status,
        )
    };
    let had_idempotency_claim = idempotency_store_key.is_some();

    let (artifact_deleted, artifact_existed, artifact_replayed, artifact_path) =
        match uploaded_node_id.as_deref() {
            Some(node_id) => {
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
                        rollback_image_delete_claim(
                            &state,
                            &image_id,
                            &previous_status,
                            &operation_id,
                            had_idempotency_claim,
                        )
                        .await;
                        return Err(error);
                    }
                };
                if let Err(error) = validate_image_delete_result(&result, &image_id, node_id) {
                    rollback_image_delete_claim(
                        &state,
                        &image_id,
                        &previous_status,
                        &operation_id,
                        had_idempotency_claim,
                    )
                    .await;
                    return Err(error);
                }
                (
                    result.deleted,
                    result.existed,
                    result.replayed,
                    Some(result.absolute_path),
                )
            }
            None => (false, false, false, None),
        };

    // Finalize in a second short write transaction: re-read the row and
    // references under the lock, soft-delete metadata, finish the idempotency
    // row, and commit the adopted audit evidence atomically. If any check
    // fails, restore the prior status and drop only our Running claim.
    let finalize_result: Result<Json<Value>, BffError> = async {
        let mut tx = state
            .pool
            .begin_with("BEGIN IMMEDIATE;")
            .await
            .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;
        let row: Option<ImageDeleteSnapshotRow> = sqlx::query_as(
            "SELECT node_id, source_url, display_name, usage_count, status FROM images \
             WHERE image_id = ?",
        )
        .bind(&image_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("db error: {}", e)))?;
        let Some((
            current_node_id,
            current_source_url,
            current_display_name,
            current_usage,
            current_status,
        )) = row
        else {
            return Err(BffError::NotFound(format!("image {} not found", image_id)));
        };
        if current_status != "deleting"
            || current_node_id != node_id
            || current_source_url != source_url
            || current_display_name != display_name
        {
            return Err(BffError::Conflict(format!(
                "image {image_id} changed while its artifact delete was in flight"
            )));
        }
        let (vds_refs, template_refs, boot_set_refs) = count_image_references_on(
            &mut tx,
            &image_id,
            source_url.as_deref(),
            display_name.as_deref(),
        )
        .await
        .map_err(|e| BffError::Internal(format!("db error: {}", e)))?;
        if current_usage > 0 || vds_refs > 0 || template_refs > 0 || boot_set_refs > 0 {
            return Err(image_in_use_error(
                &image_id,
                current_usage,
                vds_refs,
                template_refs,
                boot_set_refs,
            ));
        }
        let usage = current_usage;
        sqlx::query(
            "UPDATE images SET status = 'deleted', updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             WHERE image_id = ? AND status = 'deleting'",
        )
        .bind(&image_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to delete image: {}", e)))?;
        if let Some(store_key) = idempotency_store_key.as_deref() {
            let updated = sqlx::query(
                "UPDATE operations SET status = 'Succeeded', completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
                 WHERE operation_id = ? AND idempotency_key = ? AND status = 'Running'",
            )
            .bind(&operation_id)
            .bind(store_key)
            .execute(&mut *tx)
            .await
            .map_err(|error| {
                BffError::Internal(format!(
                    "failed to record image delete idempotency operation: {error}"
                ))
            })?;
            if updated.rows_affected() != 1 {
                return Err(BffError::Internal(
                    "image delete idempotency claim disappeared before commit".to_string(),
                ));
            }
        }
        commit_adopted_mutation(tx, ticket.as_ref()).await?;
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
    .await;
    match finalize_result {
        Ok(response) => {
            state.cache.invalidate("overview").await;
            Ok(response)
        }
        Err(error) => {
            rollback_image_delete_claim(
                &state,
                &image_id,
                &previous_status,
                &operation_id,
                had_idempotency_claim,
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
/// have published an artifact, the drop monitor waits for the task outcome
/// (closing the request stream first) and reclaims/releases only when the
/// control plane actually reported success.
struct UploadReclaimContext {
    mutations: std::sync::Arc<dyn crate::mutations::MutationService>,
    image_id: String,
    node_id: String,
    operation_id: String,
    requested_by: String,
}

struct UploadTaskGuard {
    handle: Option<tokio::task::JoinHandle<Result<crate::mutations::ImageUploadResult, BffError>>>,
    reclaim: Option<UploadReclaimContext>,
}

impl UploadTaskGuard {
    fn new(
        handle: tokio::task::JoinHandle<Result<crate::mutations::ImageUploadResult, BffError>>,
        reclaim: UploadReclaimContext,
    ) -> Self {
        Self {
            handle: Some(handle),
            reclaim: Some(reclaim),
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
        self.reclaim = None;
        result
    }
}

impl Drop for UploadTaskGuard {
    fn drop(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };
        let Some(ctx) = self.reclaim.take() else {
            handle.abort();
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            handle.abort();
            return;
        };
        runtime.spawn(async move {
            let mut handle = handle;
            match tokio::time::timeout(Duration::from_secs(60), &mut handle).await {
                Ok(Ok(Ok(_result))) => {
                    let _ = reclaim_failed_upload_artifact_with(
                        &ctx.mutations,
                        &ctx.image_id,
                        &ctx.node_id,
                        &ctx.operation_id,
                        &ctx.requested_by,
                    )
                    .await;
                }
                Ok(_) => {}
                Err(_) => handle.abort(),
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

/// #1208: after a CP upload result exists, every BFF-side failure must reclaim
/// the published node artifact. Releasing the CP in-flight budget reservation
/// is safe only when that cleanup confirms the artifact is gone (`deleted` or
/// never `existed`); otherwise keep it counted and surface the original error.
async fn reclaim_failed_upload_artifact_with(
    mutations: &std::sync::Arc<dyn crate::mutations::MutationService>,
    image_id: &str,
    node_id: &str,
    operation_id: &str,
    requested_by: &str,
) -> bool {
    let cleanup = mutations
        .delete_image(
            crate::mutations::ImageDeleteSpec {
                image_id: image_id.to_string(),
                operation_id: chv_common::gen_resource_id(),
                node_id: node_id.to_string(),
                requested_by: requested_by.to_string(),
            },
            None,
        )
        .await;
    let confirmed = match cleanup {
        Ok(result) => match validate_image_delete_result(&result, image_id, node_id) {
            Ok(()) => {
                let absent = result.deleted || !result.existed;
                if !absent {
                    tracing::warn!(
                        %image_id,
                        %node_id,
                        %operation_id,
                        "image cleanup did not confirm artifact deletion; retaining upload reservation"
                    );
                }
                absent
            }
            Err(error) => {
                tracing::warn!(
                    %image_id,
                    %node_id,
                    %operation_id,
                    ?error,
                    "image cleanup returned an invalid result; retaining upload reservation"
                );
                false
            }
        },
        Err(cleanup_error) => {
            tracing::warn!(
                %image_id,
                %node_id,
                %operation_id,
                error = ?cleanup_error,
                "failed to reclaim image artifact after upload failure; retaining upload reservation"
            );
            false
        }
    };
    if confirmed {
        if let Err(error) = mutations.release_image_upload(operation_id).await {
            tracing::warn!(
                %image_id,
                %operation_id,
                error = ?error,
                "confirmed image cleanup but failed to release upload reservation"
            );
        }
    }
    confirmed
}

async fn reclaim_failed_upload_artifact(
    state: &AppState,
    image_id: &str,
    node_id: &str,
    operation_id: &str,
    requested_by: &str,
) -> bool {
    reclaim_failed_upload_artifact_with(
        &state.mutations,
        image_id,
        node_id,
        operation_id,
        requested_by,
    )
    .await
}

async fn reconcile_failed_image_upload(
    state: &AppState,
    image_id: &str,
    node_id: &str,
    operation_id: &str,
    requested_by: &str,
    original: BffError,
) -> BffError {
    let _ =
        reclaim_failed_upload_artifact(state, image_id, node_id, operation_id, requested_by).await;
    original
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
        let mutations = state.mutations.clone();
        let ticket_owned = ticket.as_ref().cloned();
        let mut upload_guard = UploadTaskGuard::new(
            tokio::spawn(async move {
                mutations
                    .upload_image(spec, rx, ticket_owned.as_ref())
                    .await
            }),
            UploadReclaimContext {
                mutations: state.mutations.clone(),
                image_id: image_id.clone(),
                node_id: meta.node_id.clone(),
                operation_id: operation_id.clone(),
                requested_by: claims.sub.clone(),
            },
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
                    &state,
                    &image_id,
                    &meta.node_id,
                    &operation_id,
                    &claims.sub,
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
            return Err(reconcile_failed_image_upload(
                &state,
                &image_id,
                &meta.node_id,
                &operation_id,
                &claims.sub,
                error,
            )
            .await);
        }
        let size_bytes = match i64::try_from(result.size_bytes) {
            Ok(size) => size,
            Err(_) => {
                return Err(reconcile_failed_image_upload(
                    &state,
                    &image_id,
                    &meta.node_id,
                    &operation_id,
                    &claims.sub,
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
            commit_adopted_mutation(tx_db, ticket.as_ref()).await?;
            Ok(UploadCommitOutcome::Committed)
        }
        .await;
        match commit_result {
            Ok(UploadCommitOutcome::Committed) => {}
            Ok(UploadCommitOutcome::Replay(record)) => {
                let _ = reclaim_failed_upload_artifact(
                    &state,
                    &image_id,
                    &meta.node_id,
                    &operation_id,
                    &claims.sub,
                )
                .await;
                return replay_image_upload_operation(
                    &state,
                    &record,
                    &upload_fingerprint,
                    idempotency_key.as_deref().unwrap_or_default(),
                )
                .await;
            }
            Err(error) => {
                return Err(reconcile_failed_image_upload(
                    &state,
                    &image_id,
                    &meta.node_id,
                    &operation_id,
                    &claims.sub,
                    error,
                )
                .await);
            }
        }
        if let Err(error) = state.mutations.release_image_upload(&operation_id).await {
            tracing::warn!(
                %image_id,
                %operation_id,
                error = ?error,
                "image metadata committed but failed to release upload reservation"
            );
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
}
