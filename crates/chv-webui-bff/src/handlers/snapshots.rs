use axum::{extract::State, response::Json};
use serde_json::{json, Value};

use super::power_state::{
    explicit_observed_power, is_authority_state, is_live_power_state, is_running_power_state,
};
use crate::audit::{commit_adopted_mutation, AuditTicket};
use crate::auth::BearerToken;
use crate::router::AppState;
use crate::BffError;

#[derive(sqlx::FromRow)]
struct SnapshotRow {
    snapshot_id: String,
    vm_id: String,
    name: String,
    description: String,
    size_bytes: i64,
    includes_memory: i64,
    snapshot_path: String,
    status: String,
    created_at: String,
}

/// How a failed snapshot dispatch leaves the pre-inserted `creating` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotDispatchFailure {
    /// The control plane definitively refused the request (not found, invalid
    /// request, state conflict, auth). It never accepted the mutation, so no
    /// artifact can be produced at `snapshot_path`; the row can be deleted.
    DefiniteRejection,
    /// Transport-level ambiguity (`BffError::Internal` and any unexpected
    /// error): the control plane may have accepted the dispatch before the
    /// failure surfaced (for example a timeout after accept). The agent may
    /// still materialize the artifact, so the row is kept — marked `failed` —
    /// as the only discoverable pointer to that path for cleanup.
    Ambiguous,
}

/// Resolve whether a snapshot created now includes guest memory/device state.
///
/// Authority `Failed`/`Pending` wins over stale observations; otherwise an
/// explicit observed power state wins, and without one a legacy unknown-health
/// projection stays conservative (includes memory). Paused and other live VMM
/// states include memory even though restore's running-state gate differs.
fn snapshot_includes_memory(
    runtime_status: Option<&str>,
    health_status: Option<&str>,
    observed_power_state: Option<&str>,
) -> bool {
    if is_authority_state(runtime_status) {
        return false;
    }
    match explicit_observed_power(observed_power_state) {
        Some(observed) => is_live_power_state(observed),
        None => health_status == Some("Unknown") || runtime_status.is_some_and(is_live_power_state),
    }
}

fn classify_snapshot_dispatch_failure(error: &BffError) -> SnapshotDispatchFailure {
    match error {
        BffError::NotFound(_)
        | BffError::BadRequest(_)
        | BffError::Conflict(_)
        | BffError::Unauthorized(_)
        | BffError::Forbidden(_) => SnapshotDispatchFailure::DefiniteRejection,
        _ => SnapshotDispatchFailure::Ambiguous,
    }
}

/// Apply the rollback policy to the `creating` row after dispatch failed.
///
/// `vm_snapshots` has no `error_message` column, so the failure detail is only
/// logged server-side; `status = 'failed'` is the durable marker that the
/// attempt did not complete while the row (and its `snapshot_path`) remains
/// discoverable for cleanup.
async fn reconcile_failed_snapshot_dispatch(
    pool: &sqlx::SqlitePool,
    snapshot_id: &str,
    failure: SnapshotDispatchFailure,
) -> Result<(), sqlx::Error> {
    match failure {
        SnapshotDispatchFailure::DefiniteRejection => {
            sqlx::query("DELETE FROM vm_snapshots WHERE snapshot_id = ?")
                .bind(snapshot_id)
                .execute(pool)
                .await?;
        }
        SnapshotDispatchFailure::Ambiguous => {
            sqlx::query("UPDATE vm_snapshots SET status = 'failed' WHERE snapshot_id = ?")
                .bind(snapshot_id)
                .execute(pool)
                .await?;
        }
    }
    Ok(())
}

pub async fn list_vm_snapshots(
    BearerToken(claims): BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let vm_id = payload
        .get("vm_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing vm_id".into()))?;

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
    super::vms::require_vm_owner(&mut conn, vm_id, &claims.sub, claims.role == "admin").await?;
    // Do not hold a connection across the snapshot query; a single-connection
    // pool would otherwise self-block.
    drop(conn);

    let rows = sqlx::query_as::<_, SnapshotRow>(
        r#"
        SELECT snapshot_id, vm_id, name, description, size_bytes,
               includes_memory, snapshot_path, status, created_at
        FROM vm_snapshots
        WHERE vm_id = ?
        ORDER BY created_at DESC
        "#,
    )
    .bind(vm_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to list snapshots: {}", e)))?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.snapshot_id,
                "snapshot_id": r.snapshot_id,
                "vm_id": r.vm_id,
                "name": r.name,
                "description": r.description,
                "size_bytes": r.size_bytes,
                "includes_memory": r.includes_memory != 0,
                "snapshot_path": r.snapshot_path,
                "status": r.status,
                "created_at": r.created_at,
            })
        })
        .collect();

    Ok(Json(json!({ "items": items })))
}

pub async fn create_snapshot(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let vm_id = payload
        .get("vm_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing vm_id".into()))?
        .to_string();

    if !chv_common::validate_id(&vm_id) {
        return Err(BffError::BadRequest("invalid vm_id format".into()));
    }

    let name = payload
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing name".into()))?
        .to_string();

    let description = payload
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    // Verify the VM exists and the caller owns it
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
    super::vms::require_vm_owner(&mut conn, &vm_id, &claims.sub, claims.role == "admin").await?;
    // Do not hold a pool connection across the dispatch and the snapshot-row
    // writes; a single-connection pool would otherwise self-block.
    drop(conn);

    // Derive snapshot memory metadata from the VM's observed state at
    // snapshot time, never from the client payload.
    let (runtime_status, health_status, observed_power_state): (
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT runtime_status, health_status, observed_power_state \
         FROM vm_observed_state WHERE vm_id = ?",
    )
    .bind(&vm_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get vm power state: {}", e)))?
    .unwrap_or((None, None, None));

    let includes_memory = snapshot_includes_memory(
        runtime_status.as_deref(),
        health_status.as_deref(),
        observed_power_state.as_deref(),
    );

    let snapshot_id = chv_common::gen_resource_id();
    ticket.set_resource(Some("snapshot"), Some(&snapshot_id));
    let snapshot_path = state
        .agent_runtime_dir
        .join("vms")
        .join(&vm_id)
        .join("snapshots")
        .join(&snapshot_id);
    let snapshot_path = snapshot_path.to_string_lossy().to_string();

    // The BFF's tracking row and this request's audit evidence commit in
    // one transaction before dispatch (#1056). The control-plane operation
    // acceptance is dispatched without the ticket: the evidence row is
    // already durable, so a crash at any point after this commit cannot lose
    // the audit trail, and a definite rejection below deletes the row while
    // the middleware patches the committed pending row to failed/500.
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin snapshot create: {e}")))?;
    sqlx::query(
        r#"
        INSERT INTO vm_snapshots
            (snapshot_id, vm_id, name, description, includes_memory, snapshot_path, status)
        VALUES (?, ?, ?, ?, ?, ?, 'creating')
        "#,
    )
    .bind(&snapshot_id)
    .bind(&vm_id)
    .bind(&name)
    .bind(&description)
    .bind(includes_memory as i64)
    .bind(&snapshot_path)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert snapshot: {}", e)))?;
    commit_adopted_mutation(tx, ticket.as_ref()).await?;

    // Dispatch snapshot operation through control plane. A failed dispatch must
    // not leave a permanent `creating` zombie (nothing reaps it), but the
    // rollback differs by failure class: only a definite rejection proves the
    // control plane never accepted the mutation. On an ambiguous transport
    // failure (timeout after accept) the agent may still materialize the
    // artifact, so keep the row — marked `failed` — along with the committed
    // outbox row the middleware patches to failed/500 as the discoverable
    // pointer to `snapshot_path` for cleanup.
    let response = match state
        .mutations
        .snapshot_vm_with_audit(
            vm_id.clone(),
            snapshot_path.clone(),
            claims.sub.clone(),
            None,
        )
        .await
    {
        Ok(response) => response,
        Err(e) => {
            let failure = classify_snapshot_dispatch_failure(&e);
            if let Err(cleanup) =
                reconcile_failed_snapshot_dispatch(&state.pool, &snapshot_id, failure).await
            {
                tracing::warn!(
                    snapshot_id = %snapshot_id,
                    failure = ?failure,
                    error = %cleanup,
                    "failed to reconcile snapshot row after dispatch failure"
                );
            }
            return Err(BffError::Internal(format!(
                "failed to dispatch snapshot: {:?}",
                e
            )));
        }
    };

    // Evidence was committed with the row above. Keep the tracing-only
    // compatibility log; the durable row comes from the outbox.
    crate::audit::log_mutation(&claims.sub, "create_snapshot", "vm", &vm_id);

    tracing::info!(
        snapshot_id = %snapshot_id,
        vm_id = %vm_id,
        task_id = %response.task_id,
        "snapshot dispatched"
    );
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "accepted": true,
        "task_id": response.task_id,
        "snapshot_id": snapshot_id,
        "vm_id": vm_id,
        "summary": format!("Snapshot '{}' creation accepted for VM {}", name, vm_id),
        "next_refresh_path": format!("/v1/tasks/{}", response.task_id),
        "warning": null,
    })))
}

/// Validate and resolve a snapshot artifact path.
///
/// The path is produced by `create_snapshot`, but treat the stored value as
/// untrusted on the way out: refuse `..` components, anything outside the VM's
/// own `snapshots/` directory, the snapshots directory itself, and any
/// symlinked ancestor from the artifact up to the agent runtime dir (including
/// `<root>/vms` and `<root>/vms/<vm_id>`). A corrupt row therefore cannot turn
/// a delete into an arbitrary filesystem removal or redirect it through a
/// symlink. For delete, a final-component symlink is allowed: removal uses
/// `symlink_metadata` + `remove_file`, which unlinks the link itself rather
/// than following it. Restore uses [`snapshot_artifact_path_for_restore`],
/// which additionally rejects a final-component symlink because the agent
/// will consume the artifact rather than unlink it.
///
/// Validation failures are about the STORED row, not the caller's request, so
/// they surface as [`BffError::Internal`] (the client asked to delete or
/// restore a real snapshot; the server's stored path is corrupt).
fn snapshot_artifact_path(
    root: &std::path::Path,
    vm_id: &str,
    snapshot_path: &str,
) -> Result<std::path::PathBuf, BffError> {
    snapshot_artifact_path_with_leaf_policy(root, vm_id, snapshot_path, true)
}

/// Restore-specific artifact path validation. Shares the delete path's lexical
/// confinement and ancestor-symlink rejection, but also rejects a symlink at
/// the final leaf so a corrupt row cannot redirect the restore consumer
/// through a link. Leaf absence is allowed: remote-agent artifacts may not be
/// locally present on the BFF host, and the agent runtime performs the full
/// artifact validation.
///
/// The stored path and VM id are also checked against the same strict shape
/// rules the Core journal accept boundary enforces (see
/// `cellhv_core_operations::validate_restore_snapshot_path` and the control
/// plane's mirrored copy). Without this, a corrupt stored row with a
/// backslash, dot segment, trailing slash, NUL, over-long value, or unsafe
/// leaf/VM id could pass the BFF when the leaf happens to be missing and then
/// be rejected later as an `InvalidArgument` (HTTP 400), even though the
/// caller did nothing wrong: this is a server-side corrupt-row error.
fn snapshot_artifact_path_for_restore(
    root: &std::path::Path,
    vm_id: &str,
    snapshot_path: &str,
) -> Result<std::path::PathBuf, BffError> {
    require_strict_safe_restore_id(vm_id, "vm_id")?;
    validate_restore_snapshot_path(snapshot_path)?;
    snapshot_artifact_path_with_leaf_policy(root, vm_id, snapshot_path, false)
}

/// Mirror of the Core/control-plane strict safe identifier predicate.
fn require_strict_safe_restore_id(value: &str, field: &str) -> Result<(), BffError> {
    if !chv_common::is_safe_id(value) {
        return Err(BffError::Internal(format!(
            "stored snapshot {field} must be a safe ASCII identifier \
             (letters, digits, '.', '_', '-'; no '..')"
        )));
    }
    Ok(())
}

/// Mirror of `validate_restore_snapshot_path` at the Core journal and
/// control-plane accept boundaries so BFF stored-row validation cannot drift.
/// Every failure describes the stored row, so it is a server-side
/// [`BffError::Internal`] rather than a caller 400.
fn validate_restore_snapshot_path(snapshot_path: &str) -> Result<(), BffError> {
    use std::path::{Component, Path};

    fn invalid(reason: &str) -> BffError {
        BffError::Internal(format!("stored snapshot artifact path {reason}"))
    }

    if snapshot_path.is_empty() {
        return Err(invalid("must not be empty"));
    }
    if snapshot_path.len() > 4096 {
        return Err(invalid("must be at most 4096 bytes"));
    }
    if snapshot_path.contains('\0') {
        return Err(invalid("must not contain NUL bytes"));
    }
    if snapshot_path.contains('\\') {
        return Err(invalid("must not contain backslash separators"));
    }
    if snapshot_path.ends_with('/') {
        return Err(invalid("must not end with a slash"));
    }
    let path = Path::new(snapshot_path);
    let absolute = path.is_absolute();
    // Reject raw dot segments and malformed separators that `Components`
    // would otherwise normalize away (for example `/a/./b` or `/a//b`).
    for (index, segment) in snapshot_path.split('/').enumerate() {
        if absolute && index == 0 && segment.is_empty() {
            continue;
        }
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(invalid(
                "must contain only non-empty non-dot path components",
            ));
        }
    }
    let mut normal_components = 0usize;
    for component in path.components() {
        match component {
            Component::Prefix(_) => {
                return Err(invalid("must not contain a path prefix"));
            }
            Component::ParentDir => {
                return Err(invalid("must not contain '..'"));
            }
            Component::CurDir => {
                return Err(invalid("must not contain '.' components"));
            }
            Component::RootDir => {
                if !absolute {
                    return Err(invalid("root component is inconsistent"));
                }
            }
            Component::Normal(part) => {
                let Some(part) = part.to_str() else {
                    return Err(invalid("must be valid UTF-8"));
                };
                if part.is_empty() || part == "." || part == ".." {
                    return Err(invalid("must contain only normal components"));
                }
                normal_components += 1;
            }
        }
    }
    if normal_components == 0 {
        return Err(invalid("must name a snapshot file"));
    }
    if !absolute && normal_components != 1 {
        return Err(invalid("relative path must be a single file name"));
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("must end in a file name"))?;
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return Err(invalid("final filename must be a safe ASCII identifier"));
    }
    require_strict_safe_restore_id(file_name, "artifact path")?;
    Ok(())
}

fn snapshot_artifact_path_with_leaf_policy(
    root: &std::path::Path,
    vm_id: &str,
    snapshot_path: &str,
    allow_leaf_symlink: bool,
) -> Result<std::path::PathBuf, BffError> {
    use std::path::Component;

    let path = std::path::PathBuf::from(snapshot_path);
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        tracing::warn!(
            snapshot_path = %snapshot_path,
            "refusing to remove snapshot artifact containing '..'"
        );
        return Err(BffError::Internal(
            "stored snapshot artifact path contains '..'".into(),
        ));
    }

    let expected_root = root.join("vms").join(vm_id).join("snapshots");
    if path == expected_root || !path.starts_with(&expected_root) {
        tracing::warn!(
            snapshot_path = %snapshot_path,
            root = %expected_root.display(),
            "refusing to remove snapshot artifact outside the VM snapshot directory"
        );
        return Err(BffError::Internal(
            "stored snapshot artifact path is outside the VM snapshot directory".into(),
        ));
    }

    // Lexical confinement is not enough: an attacker-controlled symlink at an
    // ancestor (inside the snapshots tree, or the `<vm_id>` component above it)
    // would make `remove_dir_all`/`remove_file` operate outside the intended
    // tree. Walk every ancestor up to (but not including) the trusted agent
    // runtime dir and reject symlinked components. A missing ancestor is fine
    // (the artifact cannot exist through it).
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir == root || !dir.starts_with(root) {
            break;
        }
        match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                tracing::warn!(
                    snapshot_path = %snapshot_path,
                    symlink = %dir.display(),
                    "refusing to remove snapshot artifact through a symlinked directory"
                );
                return Err(BffError::Internal(
                    "stored snapshot artifact path traverses a symlinked directory".into(),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(BffError::Internal(format!(
                    "failed to inspect snapshot artifact ancestor: {e}"
                )))
            }
        }
        current = dir.parent();
    }

    if !allow_leaf_symlink {
        // Normalize trailing/redundant separators before the leaf `lstat`:
        // on Unix `lstat("link/")` resolves through the symlink because the
        // trailing slash forces directory traversal.
        let leaf_path: std::path::PathBuf = path.components().collect();
        match std::fs::symlink_metadata(&leaf_path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                tracing::warn!(
                    snapshot_path = %snapshot_path,
                    "refusing to restore snapshot artifact through a final symlink"
                );
                return Err(BffError::Internal(
                    "stored snapshot artifact path is a symlink".into(),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(BffError::Internal(format!(
                    "failed to inspect snapshot artifact: {e}"
                )));
            }
        }
    }

    Ok(path)
}

/// Remove a validated artifact path. A missing artifact is success (an earlier
/// create may have failed before materializing it). A final-component symlink
/// is unlinked, never followed.
async fn remove_snapshot_artifact_path(path: &std::path::Path) -> Result<(), BffError> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_dir() => tokio::fs::remove_dir_all(path)
            .await
            .map_err(|e| BffError::Internal(format!("failed to remove snapshot directory: {e}"))),
        Ok(_) => tokio::fs::remove_file(path)
            .await
            .map_err(|e| BffError::Internal(format!("failed to remove snapshot file: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(BffError::Internal(format!(
            "failed to inspect snapshot artifact: {e}"
        ))),
    }
}

/// Remove a snapshot's backing artifact before its row is deleted.
///
/// A refused/unsafe path is an error, not a silent success: the row is kept so
/// the leak is visible and retryable instead of leaving an orphan artifact
/// forever. A missing artifact remains success.
async fn remove_snapshot_artifact(
    state: &AppState,
    vm_id: &str,
    snapshot_path: &str,
) -> Result<(), BffError> {
    if snapshot_path.is_empty() {
        return Ok(());
    }
    let path = snapshot_artifact_path(&state.agent_runtime_dir, vm_id, snapshot_path)?;
    remove_snapshot_artifact_path(&path).await
}

/// Acquire the shared restore/snapshot-delete guard lock for the snapshot's
/// VM runtime directory. The runtime holds the same lock from before restore
/// pin validation/staging through durable pin creation, so the delete guard
/// check and artifact removal cannot interleave with a restore start.
async fn acquire_snapshot_delete_restore_guard(
    state: &AppState,
    vm_id: &str,
) -> Result<Option<chv_common::restore_pin::RestoreGuardLock>, BffError> {
    let runtime_dir = state.agent_runtime_dir.clone();
    let vm_id_owned = vm_id.to_string();
    let acquired = tokio::task::spawn_blocking(move || {
        chv_common::restore_pin::acquire_restore_guard_lock_if_vm_dir_exists(
            &runtime_dir,
            &vm_id_owned,
        )
    })
    .await
    .map_err(|error| {
        BffError::Internal(format!("snapshot restore guard lock task failed: {error}"))
    })?;
    acquired.map_err(|error| BffError::ClusterApi {
        status: 409,
        code: "SNAPSHOT_RESTORE_GUARD_INVALID".to_string(),
        message: format!(
            "cannot acquire the OnDemand restore guard lock for VM {vm_id}: {error}; \
             refusing snapshot delete"
        ),
    })
}

/// Refuse snapshot deletion while an active OnDemand restore pin protects the
/// snapshot backing file. Runs before any artifact/row/audit side effect and
/// fails closed on malformed/unreadable pin state.
fn ensure_snapshot_not_pinned_for_delete(
    state: &AppState,
    snapshot: &SnapshotRow,
) -> Result<(), BffError> {
    let pin = chv_common::restore_pin::read_restore_pin(&state.agent_runtime_dir, &snapshot.vm_id)
        .map_err(|error| BffError::ClusterApi {
            status: 409,
            code: "SNAPSHOT_RESTORE_GUARD_INVALID".to_string(),
            message: format!(
                "cannot verify the OnDemand restore guard for VM {}: {error}; \
                 refusing snapshot delete",
                snapshot.vm_id
            ),
        })?;
    let Some(pin) = pin else {
        return Ok(());
    };
    let protects = chv_common::restore_pin::pin_protects_snapshot(
        &pin,
        &state.agent_runtime_dir,
        &snapshot.vm_id,
        &snapshot.snapshot_path,
    )
    .map_err(|error| BffError::ClusterApi {
        status: 409,
        code: "SNAPSHOT_RESTORE_GUARD_INVALID".to_string(),
        message: format!(
            "cannot compare the OnDemand restore guard for VM {} with snapshot {}: {error}; \
             refusing snapshot delete",
            snapshot.vm_id, snapshot.snapshot_id
        ),
    })?;
    if protects {
        return Err(BffError::ClusterApi {
            status: 409,
            code: "SNAPSHOT_IN_USE_BY_ONDEMAND_RESTORE".to_string(),
            message: format!(
                "snapshot {} is backing an active OnDemand restore of VM {}; \
                 stop or delete the VM before deleting this snapshot",
                snapshot.snapshot_id, snapshot.vm_id
            ),
        });
    }
    Ok(())
}

pub async fn delete_snapshot(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let snapshot_id = payload
        .get("snapshot_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing snapshot_id".into()))?
        .to_string();
    ticket.set_resource(Some("snapshot"), Some(&snapshot_id));

    // Fetch the snapshot to get its vm_id and verify it exists before deleting
    let snapshot = sqlx::query_as::<_, SnapshotRow>(
        "SELECT snapshot_id, vm_id, name, description, size_bytes, \
         includes_memory, snapshot_path, status, created_at \
         FROM vm_snapshots WHERE snapshot_id = ?",
    )
    .bind(&snapshot_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to look up snapshot: {}", e)))?
    .ok_or_else(|| BffError::NotFound(format!("snapshot {} not found", snapshot_id)))?;

    // Verify the user owns the VM this snapshot belongs to
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
    super::vms::require_vm_owner(
        &mut conn,
        &snapshot.vm_id,
        &claims.sub,
        claims.role == "admin",
    )
    .await?;
    drop(conn);

    // Serialize the guard check and artifact removal with runtime restore
    // pin acquisition/staging via the shared cross-process lock. The lock is
    // held across both steps so a restore cannot stage/write a pin after the
    // check but before the canonical artifact is unlinked.
    let restore_guard = acquire_snapshot_delete_restore_guard(&state, &snapshot.vm_id).await?;

    // Fail closed before any destructive side effect when an active OnDemand
    // restore depends on this snapshot backing file.
    ensure_snapshot_not_pinned_for_delete(&state, &snapshot)?;

    // Remove the backing artifact before the row that points at it. If the
    // removal fails, keep the row so a retry is possible; deleting the row
    // first would orphan the artifact with no way to find it again.
    remove_snapshot_artifact(&state, &snapshot.vm_id, &snapshot.snapshot_path).await?;
    drop(restore_guard);

    crate::audit::log_mutation(&claims.sub, "delete_snapshot", "snapshot", &snapshot_id);

    // #706: the row delete and its audit evidence share one commit. The
    // artifact removal above is external work that precedes the transaction;
    // a crash between them leaves the row (and its pointer) intact, which is
    // the retryable shape this handler already had.
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin snapshot delete: {}", e)))?;
    sqlx::query("DELETE FROM vm_snapshots WHERE snapshot_id = ?")
        .bind(&snapshot_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to delete snapshot: {}", e)))?;
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "accepted": true,
        "snapshot_id": snapshot_id,
        "summary": format!("Snapshot {} deleted", snapshot_id),
    })))
}

/// Parse the optional caller-observed VM desired generation for restore.
///
/// Absence and explicit JSON null mean "not supplied" (`None`, legacy
/// compatible). Any other value must be a JSON unsigned integer that fits the
/// durable signed 64-bit journal column; malformed or unrepresentable values
/// are caller errors rejected before any lookup or dispatch.
fn parse_expected_generation(payload: &Value) -> Result<Option<u64>, BffError> {
    let value = match payload.get("expected_generation") {
        None | Some(Value::Null) => return Ok(None),
        Some(value) => value.as_u64().ok_or_else(|| {
            BffError::BadRequest(
                "expected_generation must be an unsigned integer when supplied".into(),
            )
        })?,
    };
    if i64::try_from(value).is_err() {
        return Err(BffError::BadRequest(format!(
            "expected_generation {value} must fit in a signed 64-bit integer"
        )));
    }
    Ok(Some(value))
}

/// Parse optional CH v53 restore overrides from the BFF restore payload.
///
/// Absent/null fields mean "omitted" and preserve the pre-#1259 defaults.
/// Explicit values are validated before any lookup, authorization, audit, or
/// dispatch side effect.
fn parse_restore_options(
    payload: &Value,
) -> Result<chv_common::restore_options::RestoreOptions, BffError> {
    let prefault = match payload.get("prefault") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => {
            return Err(BffError::BadRequest(
                "prefault must be a JSON boolean when supplied".into(),
            ))
        }
    };
    let memory_restore_mode = match payload.get("memory_restore_mode") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let mode = chv_common::restore_options::MemoryRestoreMode::parse(raw.trim())
                .ok_or_else(|| {
                    BffError::BadRequest("memory_restore_mode must be 'Copy' or 'OnDemand'".into())
                })?;
            Some(mode)
        }
        Some(_) => {
            return Err(BffError::BadRequest(
                "memory_restore_mode must be a string ('Copy' or 'OnDemand') when supplied".into(),
            ))
        }
    };
    let options = chv_common::restore_options::RestoreOptions {
        prefault,
        memory_restore_mode,
    };
    options
        .validate()
        .map_err(|error| BffError::BadRequest(format!("invalid restore options: {error}")))?;
    Ok(options)
}

pub async fn restore_snapshot(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let snapshot_id = payload
        .get("snapshot_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing snapshot_id".into()))?
        .to_string();
    ticket.set_resource(Some("snapshot"), Some(&snapshot_id));
    let expected_generation = parse_expected_generation(&payload)?;
    let restore_options = parse_restore_options(&payload)?;

    let row = sqlx::query_as::<_, SnapshotRow>(
        r#"
        SELECT snapshot_id, vm_id, name, description, size_bytes,
               includes_memory, snapshot_path, status, created_at
        FROM vm_snapshots
        WHERE snapshot_id = ?
        "#,
    )
    .bind(&snapshot_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to look up snapshot: {}", e)))?;

    let snapshot =
        row.ok_or_else(|| BffError::NotFound(format!("snapshot {} not found", snapshot_id)))?;

    // Verify the caller owns the VM this snapshot belongs to
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
    super::vms::require_vm_owner(
        &mut conn,
        &snapshot.vm_id,
        &claims.sub,
        claims.role == "admin",
    )
    .await?;
    drop(conn);

    // Validate the stored artifact path before dispatch. The agent runtime
    // performs full availability/artifact validation; this BFF check rejects
    // corrupt rows (lexical escape, symlinked ancestors, or a final symlink)
    // without requiring the artifact to be locally present.
    snapshot_artifact_path_for_restore(
        &state.agent_runtime_dir,
        &snapshot.vm_id,
        &snapshot.snapshot_path,
    )?;

    // Check VM power state — must be stopped before restoring a snapshot
    let (runtime_status, health_status, observed_power_state): (
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT runtime_status, health_status, observed_power_state \
         FROM vm_observed_state WHERE vm_id = ?",
    )
    .bind(&snapshot.vm_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get vm power state: {}", e)))?
    .unwrap_or((None, None, None));

    // Authority Failed/Pending is not a confirmed stopped observation: fail
    // closed even when a stale explicit observed power says Stopped.
    if is_authority_state(runtime_status.as_deref()) {
        return Err(BffError::BadRequest(format!(
            "VM power state is authoritative {} (not confirmed stopped); restore refused",
            runtime_status.as_deref().unwrap_or("Unknown")
        )));
    }

    let explicit_observed = explicit_observed_power(observed_power_state.as_deref());
    // Fail closed when no explicit observation exists and the legacy signal
    // is an unknown-health projection: a restore must never proceed on an
    // unverified power state (a desired-Stopped fragment while the guest
    // genuinely runs would otherwise pass).
    if explicit_observed.is_none() && health_status.as_deref() == Some("Unknown") {
        return Err(BffError::BadRequest(
            "VM observed power state is unknown (core-managed); verify the VM is stopped before restoring a snapshot".into(),
        ));
    }

    let is_running = match explicit_observed {
        Some(observed) => is_running_power_state(observed),
        None => runtime_status
            .as_deref()
            .is_some_and(is_running_power_state),
    };

    if is_running {
        return Err(BffError::BadRequest(
            "VM must be stopped before restoring a snapshot".into(),
        ));
    }

    crate::audit::log_mutation(&claims.sub, "restore_snapshot", "snapshot", &snapshot_id);

    // Dispatch restore operation through control plane
    let response = state
        .mutations
        .restore_snapshot_with_options_and_audit(
            snapshot.vm_id.clone(),
            snapshot.snapshot_path.clone(),
            expected_generation,
            restore_options,
            claims.sub.clone(),
            ticket.as_ref(),
        )
        .await?;

    tracing::info!(
        snapshot_id = %snapshot_id,
        vm_id = %snapshot.vm_id,
        task_id = %response.task_id,
        restore_options = %restore_options.canonical_token(),
        "restore dispatched"
    );
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;

    let mut body = json!({
        "accepted": true,
        "task_id": response.task_id,
        "snapshot_id": snapshot_id,
        "vm_id": snapshot.vm_id,
        "summary": format!("Snapshot restore accepted for VM {}", snapshot.vm_id),
        "next_refresh_path": format!("/v1/tasks/{}", response.task_id),
    });
    if restore_options.memory_restore_mode
        == Some(chv_common::restore_options::MemoryRestoreMode::OnDemand)
    {
        body["warning"] = json!(format!(
            "OnDemand restore: keep snapshot {} until VM {} is stopped or deleted; \
             deleting this snapshot is refused while the restore is active",
            snapshot_id, snapshot.vm_id
        ));
    }
    Ok(Json(body))
}

#[cfg(test)]
mod tests {
    use super::{
        classify_snapshot_dispatch_failure, parse_expected_generation,
        reconcile_failed_snapshot_dispatch, remove_snapshot_artifact_path, snapshot_artifact_path,
        snapshot_artifact_path_for_restore, snapshot_includes_memory, SnapshotDispatchFailure,
    };
    use crate::BffError;
    use serde_json::json;
    use std::path::Path;

    fn snapshots_root(root: &Path, vm_id: &str) -> std::path::PathBuf {
        root.join("vms").join(vm_id).join("snapshots")
    }

    fn assert_internal(result: Result<std::path::PathBuf, BffError>, context: &str) {
        match result {
            Err(BffError::Internal(_)) => {}
            other => panic!("{context} must be a server-side corrupt-row error, got {other:?}"),
        }
    }

    #[test]
    fn artifact_path_rejects_parent_dir_components() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let err = snapshot_artifact_path(root, "vm-1", "vms/vm-1/snapshots/../../escape")
            .expect_err("'..' must be rejected");
        assert!(
            format!("{err:?}").contains(".."),
            "unexpected error: {err:?}"
        );
        assert!(
            matches!(err, BffError::Internal(_)),
            "a corrupt stored path is a server error, not a client 400: {err:?}"
        );
    }

    #[test]
    fn artifact_path_rejects_paths_outside_the_vm_snapshot_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let other_vm = snapshots_root(root, "vm-2").join("snap-1");
        assert_internal(
            snapshot_artifact_path(root, "vm-1", &other_vm.to_string_lossy()),
            "another VM's snapshot tree",
        );

        let outside = root.join("elsewhere").join("snap-1");
        assert_internal(
            snapshot_artifact_path(root, "vm-1", &outside.to_string_lossy()),
            "a path outside the runtime dir",
        );

        let tree_root = snapshots_root(root, "vm-1");
        assert_internal(
            snapshot_artifact_path(root, "vm-1", &tree_root.to_string_lossy()),
            "the snapshots directory itself",
        );

        assert_internal(
            snapshot_artifact_path(root, "vm-1", "relative/snap-1"),
            "a relative path",
        );
    }

    #[test]
    fn artifact_path_accepts_a_valid_snapshot_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let valid = snapshots_root(root, "vm-1").join("snap-1");
        assert_eq!(
            snapshot_artifact_path(root, "vm-1", &valid.to_string_lossy()).unwrap(),
            valid
        );
    }

    #[test]
    fn artifact_path_rejects_a_symlinked_intermediate_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let inside_elsewhere = root.join("outside-target");
        std::fs::create_dir_all(&inside_elsewhere).unwrap();

        let snapshots = snapshots_root(root, "vm-1");
        std::fs::create_dir_all(&snapshots).unwrap();
        let link = snapshots.join("linked-dir");
        std::os::unix::fs::symlink(&inside_elsewhere, &link).unwrap();

        let through_link = link.join("snap-1");
        let err = snapshot_artifact_path(root, "vm-1", &through_link.to_string_lossy())
            .expect_err("a symlinked intermediate directory must be rejected");
        assert!(
            format!("{err:?}").contains("symlink"),
            "unexpected error: {err:?}"
        );
        assert!(
            matches!(err, BffError::Internal(_)),
            "a symlinked stored path is a server error, not a client 400: {err:?}"
        );
    }

    /// A symlink ABOVE the snapshots directory (`<root>/vms/<vm_id>`) is just
    /// as dangerous as one inside it: `remove_dir_all` on the artifact would
    /// operate through the link. The walk must cover the whole ancestor chain
    /// up to the agent runtime dir, not stop at `<root>/vms/<vm_id>/snapshots`.
    #[test]
    fn artifact_path_rejects_a_symlinked_vm_id_ancestor() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("vms")).unwrap();

        // `<root>/vms/vm-1` is a symlink to an attacker-controlled directory
        // containing a real `snapshots/` subtree.
        let outside_vm = root.join("outside-vm");
        std::fs::create_dir_all(outside_vm.join("snapshots")).unwrap();
        std::os::unix::fs::symlink(&outside_vm, root.join("vms").join("vm-1")).unwrap();

        let through_vm_link = snapshots_root(root, "vm-1").join("snap-1");
        let err = snapshot_artifact_path(root, "vm-1", &through_vm_link.to_string_lossy())
            .expect_err("a symlinked <vm_id> ancestor must be rejected");
        assert!(
            format!("{err:?}").contains("symlink"),
            "unexpected error: {err:?}"
        );
        assert!(
            matches!(err, BffError::Internal(_)),
            "a symlinked stored path is a server error, not a client 400: {err:?}"
        );
    }

    #[tokio::test]
    async fn removes_a_file_artifact() {
        let tmp = tempfile::tempdir().unwrap();
        let snapshots = snapshots_root(tmp.path(), "vm-1");
        std::fs::create_dir_all(&snapshots).unwrap();
        let file = snapshots.join("snap-1");
        std::fs::write(&file, b"data").unwrap();

        remove_snapshot_artifact_path(&file).await.unwrap();
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn removes_a_directory_artifact() {
        let tmp = tempfile::tempdir().unwrap();
        let snapshots = snapshots_root(tmp.path(), "vm-1");
        let dir = snapshots.join("snap-1");
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        std::fs::write(dir.join("nested").join("state"), b"data").unwrap();

        remove_snapshot_artifact_path(&dir).await.unwrap();
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn missing_artifact_is_success() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = snapshots_root(tmp.path(), "vm-1").join("never-created");
        remove_snapshot_artifact_path(&missing).await.unwrap();
    }

    #[tokio::test]
    async fn final_component_symlink_is_unlinked_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let snapshots = snapshots_root(tmp.path(), "vm-1");
        std::fs::create_dir_all(&snapshots).unwrap();

        let target = tmp.path().join("target-file");
        std::fs::write(&target, b"must survive").unwrap();
        let link = snapshots.join("snap-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let validated = snapshot_artifact_path(tmp.path(), "vm-1", &link.to_string_lossy())
            .expect("a final-component symlink is allowed");
        remove_snapshot_artifact_path(&validated).await.unwrap();

        assert!(
            std::fs::symlink_metadata(&link).is_err(),
            "the symlink itself must be removed"
        );
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"must survive",
            "removal must not follow the final symlink"
        );
    }

    #[test]
    fn restore_artifact_path_rejects_leaf_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let snapshots = snapshots_root(root, "vm-1");
        std::fs::create_dir_all(&snapshots).unwrap();

        let target_file = root.join("target-file");
        std::fs::write(&target_file, b"data").unwrap();
        let file_link = snapshots.join("snap-file-link");
        std::os::unix::fs::symlink(&target_file, &file_link).unwrap();

        let target_dir = root.join("target-dir");
        std::fs::create_dir_all(&target_dir).unwrap();
        let dir_link = snapshots.join("snap-dir-link");
        std::os::unix::fs::symlink(&target_dir, &dir_link).unwrap();

        for candidate in [
            file_link.to_string_lossy().into_owned(),
            dir_link.to_string_lossy().into_owned(),
        ] {
            let err = snapshot_artifact_path_for_restore(root, "vm-1", &candidate)
                .expect_err("restore must reject a final-component symlink");
            assert!(
                format!("{err:?}").contains("symlink"),
                "unexpected error: {err:?}"
            );
            assert!(
                matches!(err, BffError::Internal(_)),
                "a corrupt stored path is a server error, not a client 400: {err:?}"
            );
            assert!(
                snapshot_artifact_path(root, "vm-1", &candidate).is_ok(),
                "delete retains its final-symlink allowance"
            );
        }

        let dir_link_trailing = format!("{}/", dir_link.to_string_lossy());
        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", &dir_link_trailing),
            "restore trailing-slash stored path",
        );
        assert!(
            snapshot_artifact_path(root, "vm-1", &dir_link_trailing).is_ok(),
            "delete retains its historical trailing-slash allowance"
        );
    }

    #[test]
    fn restore_artifact_path_rejects_unsafe_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let traversal = snapshots_root(root, "vm-1").join("../../escape");
        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", &traversal.to_string_lossy()),
            "restore path traversal",
        );

        let other_vm = snapshots_root(root, "vm-2").join("snap-1");
        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", &other_vm.to_string_lossy()),
            "restore path in another VM's snapshot tree",
        );

        let outside = root.join("elsewhere").join("snap-1");
        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", &outside.to_string_lossy()),
            "restore path outside the runtime dir",
        );

        let tree_root = snapshots_root(root, "vm-1");
        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", &tree_root.to_string_lossy()),
            "restore path at the snapshots directory itself",
        );

        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", "relative/snap-1"),
            "restore relative path",
        );

        let inside_elsewhere = root.join("outside-target");
        std::fs::create_dir_all(&inside_elsewhere).unwrap();
        let snapshots = snapshots_root(root, "vm-1");
        std::fs::create_dir_all(&snapshots).unwrap();
        let link = snapshots.join("linked-dir");
        std::os::unix::fs::symlink(&inside_elsewhere, &link).unwrap();
        let through_link = link.join("snap-1");
        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", &through_link.to_string_lossy()),
            "restore path through a symlinked ancestor",
        );
    }

    /// Core/control-plane parity: the stored restore path and VM id must pass
    /// the strict structural rules even when the leaf is absent. These are
    /// corrupt stored-row errors (`Internal`), not caller 400s.
    #[test]
    fn restore_artifact_path_rejects_malformed_stored_shapes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let snapshots = snapshots_root(root, "vm-1");
        let valid = snapshots.join("snap-1");

        let backslash = format!("{}\\snap-1", snapshots.to_string_lossy());
        let trailing_slash = format!("{}/", valid.to_string_lossy());
        let dot_segment = format!("{}/./snap-1", snapshots.to_string_lossy());
        let double_slash = format!("{}//snap-1", snapshots.to_string_lossy());
        let dotdot_leaf = snapshots.join("bad..leaf");
        let nul = format!("{}/snap\0-1", snapshots.to_string_lossy());
        let too_long = format!("{}/{}", snapshots.to_string_lossy(), "a".repeat(4097));

        for (label, candidate) in [
            ("backslash separator", backslash),
            ("trailing slash", trailing_slash),
            ("dot segment", dot_segment),
            ("double slash", double_slash),
            (
                "unsafe leaf identifier",
                dotdot_leaf.to_string_lossy().into_owned(),
            ),
            ("NUL byte", nul),
            ("over 4096 bytes", too_long),
        ] {
            assert_internal(
                snapshot_artifact_path_for_restore(root, "vm-1", &candidate),
                label,
            );
        }

        for (label, unsafe_vm_id) in [
            ("empty vm id", ""),
            ("vm id traversal", "../vm-1"),
            ("vm id separator", "vm/1"),
            ("vm id dotdot", "vm..1"),
        ] {
            assert_internal(
                snapshot_artifact_path_for_restore(root, unsafe_vm_id, &valid.to_string_lossy()),
                label,
            );
        }
    }

    #[test]
    fn restore_artifact_path_accepts_absent_or_regular_leaf() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let snapshots = snapshots_root(root, "vm-1");
        std::fs::create_dir_all(&snapshots).unwrap();

        let missing = snapshots.join("never-created");
        assert_eq!(
            snapshot_artifact_path_for_restore(root, "vm-1", &missing.to_string_lossy()).unwrap(),
            missing,
            "a missing leaf is allowed for remote-agent paths"
        );

        let file = snapshots.join("snap-file");
        std::fs::write(&file, b"data").unwrap();
        assert_eq!(
            snapshot_artifact_path_for_restore(root, "vm-1", &file.to_string_lossy()).unwrap(),
            file
        );

        let dir = snapshots.join("snap-dir");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            snapshot_artifact_path_for_restore(root, "vm-1", &dir.to_string_lossy()).unwrap(),
            dir
        );
    }

    #[test]
    fn expected_generation_is_optional_for_legacy_callers() {
        for (payload, expected) in [
            (json!({}), None),
            (json!({ "expected_generation": null }), None),
            (json!({ "expected_generation": 0 }), Some(0)),
            (json!({ "expected_generation": 1 }), Some(1)),
            (
                json!({ "expected_generation": i64::MAX }),
                Some(i64::MAX as u64),
            ),
        ] {
            assert_eq!(
                parse_expected_generation(&payload).unwrap(),
                expected,
                "payload {payload}"
            );
        }
    }

    #[test]
    fn expected_generation_rejects_malformed_values() {
        for malformed in [
            json!("7"),
            json!(-1),
            json!(1.5),
            json!(true),
            json!({}),
            json!([]),
            serde_json::from_str::<serde_json::Value>("18446744073709551616").unwrap(),
        ] {
            let payload = json!({ "expected_generation": malformed });
            let err = parse_expected_generation(&payload)
                .expect_err("malformed expected_generation must be a caller error");
            match err {
                BffError::BadRequest(message) => assert!(
                    message.contains("expected_generation") && message.contains("unsigned integer"),
                    "unexpected message: {message}"
                ),
                other => panic!("expected BadRequest, got {other:?}"),
            }
        }
    }

    #[test]
    fn expected_generation_rejects_values_that_do_not_fit_i64() {
        for too_large in [i64::MAX as u64 + 1, u64::MAX] {
            let payload = json!({ "expected_generation": too_large });
            let err = parse_expected_generation(&payload)
                .expect_err("values beyond i64 must be rejected before dispatch");
            match err {
                BffError::BadRequest(message) => assert!(
                    message.contains("signed 64-bit"),
                    "unexpected message: {message}"
                ),
                other => panic!("expected BadRequest, got {other:?}"),
            }
        }
    }

    #[test]
    fn snapshot_includes_memory_tracks_live_observed_state_and_precedence() {
        // Live observed states (including paused) include memory.
        for (runtime, health, observed) in [
            (Some("Running"), Some("Healthy"), None),
            (Some("Paused"), Some("Healthy"), None),
            (Some("Stopped"), Some("Healthy"), Some("Paused")),
            (Some("Stopped"), Some("Healthy"), Some("Running")),
            (Some("Stopped"), Some("Healthy"), Some("Starting")),
            (Some("Stopped"), Some("Healthy"), Some("Resuming")),
            // Legacy unknown-health projection stays conservative.
            (Some("Stopped"), Some("Unknown"), None),
            (None, Some("Unknown"), None),
        ] {
            assert!(
                snapshot_includes_memory(runtime, health, observed),
                "{runtime:?}/{health:?}/{observed:?} must include memory"
            );
        }

        // Stopped observations and authority Failed/Pending exclude memory
        // even when a stale explicit observation claims a live state.
        for (runtime, health, observed) in [
            (Some("Stopped"), Some("Healthy"), Some("Stopped")),
            (Some("Stopped"), Some("Healthy"), None),
            (Some("Failed"), Some("Healthy"), Some("Running")),
            (Some("Pending"), Some("Healthy"), Some("Paused")),
            (Some("Failed"), Some("Unknown"), None),
            (Some("Pending"), Some("Unknown"), None),
        ] {
            assert!(
                !snapshot_includes_memory(runtime, health, observed),
                "{runtime:?}/{health:?}/{observed:?} must not include memory"
            );
        }
    }

    #[test]
    fn dispatch_failure_classification_splits_rejection_from_ambiguity() {
        for error in [
            BffError::NotFound("snapshot target missing".into()),
            BffError::BadRequest("invalid request".into()),
            BffError::Conflict("state conflict".into()),
            BffError::Unauthorized("no token".into()),
            BffError::Forbidden("wrong role".into()),
        ] {
            assert_eq!(
                classify_snapshot_dispatch_failure(&error),
                SnapshotDispatchFailure::DefiniteRejection,
                "{error:?} must delete the creating row: the mutation never happened"
            );
        }

        for error in [
            BffError::Internal("dispatch timeout after accept".into()),
            BffError::TooManyRequests("retry later".into()),
        ] {
            assert_eq!(
                classify_snapshot_dispatch_failure(&error),
                SnapshotDispatchFailure::Ambiguous,
                "{error:?} must keep the row: the artifact may have materialized"
            );
        }
    }

    async fn migrated_pool() -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("connect in-memory sqlite");
        chv_controlplane_store::run_migrations(&pool, None)
            .await
            .expect("run migrations");
        pool
    }

    async fn seed_creating_snapshot(pool: &sqlx::SqlitePool, snapshot_id: &str) {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-1', 'vm 1')")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO vm_snapshots \
                 (snapshot_id, vm_id, name, includes_memory, snapshot_path, status) \
             VALUES (?, 'vm-1', 'snap', 0, ?, 'creating')",
        )
        .bind(snapshot_id)
        .bind(format!("/var/lib/chv/vms/vm-1/snapshots/{snapshot_id}"))
        .execute(pool)
        .await
        .unwrap();
    }

    /// A definite rejection means the control plane never accepted the
    /// mutation, so no artifact exists and the zombie `creating` row must go.
    #[tokio::test]
    async fn definite_rejection_removes_the_creating_row() {
        let pool = migrated_pool().await;
        seed_creating_snapshot(&pool, "snap-definite").await;

        reconcile_failed_snapshot_dispatch(
            &pool,
            "snap-definite",
            SnapshotDispatchFailure::DefiniteRejection,
        )
        .await
        .unwrap();

        let count: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM vm_snapshots WHERE snapshot_id = 'snap-definite'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count.0, 0, "a definite rejection must delete the row");
    }

    /// An ambiguous (transport) failure may have been accepted by the control
    /// plane; the row is kept as `failed` so its `snapshot_path` stays
    /// discoverable for cleanup, but it is no longer an in-flight zombie.
    #[tokio::test]
    async fn ambiguous_dispatch_failure_keeps_the_row_as_failed() {
        let pool = migrated_pool().await;
        seed_creating_snapshot(&pool, "snap-ambiguous").await;

        reconcile_failed_snapshot_dispatch(
            &pool,
            "snap-ambiguous",
            SnapshotDispatchFailure::Ambiguous,
        )
        .await
        .unwrap();

        let (status, path): (String, String) = sqlx::query_as(
            "SELECT status, snapshot_path FROM vm_snapshots WHERE snapshot_id = 'snap-ambiguous'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            status, "failed",
            "an ambiguous failure must stop the row looking in-flight"
        );
        assert_eq!(
            path, "/var/lib/chv/vms/vm-1/snapshots/snap-ambiguous",
            "the artifact path must survive for discovery/cleanup"
        );
    }
}
