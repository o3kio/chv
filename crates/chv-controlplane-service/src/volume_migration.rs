//! E08: control-plane orchestration for the offline local→NFS volume copy.
//!
//! The byte loop runs in stord and the agent is a carrier (D-E08-1); this
//! module owns the parts the control plane must own:
//!
//! * the read-only accept-time preflight (§5.7 step 1),
//! * one `MigrateVolume` operation and one `volume_migrations` row in a
//!   single `BEGIN IMMEDIATE` transaction (step 2),
//! * the destination `held` lease (step 3),
//! * start / progress / digest compare / commit / close / locator swap
//!   (steps 4–6),
//! * terminal failure and rollback bookkeeping (step 7),
//! * attach/start guards (step 8), and the reaper helpers (step 9).
//!
//! Paths are node-local (D-E08-10): this module stores the absolute temp and
//! final locators the agent reports, but it never composes or opens one.

use chv_common::now_unix_ms;
use chv_config::AgentTransportConfig;
use chv_controlplane_store::{
    ExportIdentity, ExportResolveError, ExportResolveMode, LeasePurpose, NfsMountRecord,
    NodeRepository, StorageExportRepository, StorePool, VolumeLeaseError, VolumeLeaseRepository,
};
use chv_controlplane_types::domain::{NodeId, ResourceId};
use chv_errors::ChvError;
use control_plane_node_api::control_plane_node_api as proto;
use tracing::{info, warn};

use crate::node_client_pool::NodeClientPool;
use crate::node_endpoint::resolve_node_endpoint;

/// A copy is in flight. Only a terminal row may be followed by another
/// migration for the same volume (the partial unique index is the durable
/// guard; this code is the operator-facing refusal).
pub const VOLUME_MIGRATION_IN_PROGRESS: &str = "VOLUME_MIGRATION_IN_PROGRESS";
/// The source VM or volume is still attached/running (D-E08-2).
pub const VOLUME_MIGRATION_SOURCE_BUSY: &str = "VOLUME_MIGRATION_SOURCE_BUSY";
/// The source/destination classes or image format are not permitted.
pub const VOLUME_MIGRATION_UNSUPPORTED: &str = "VOLUME_MIGRATION_UNSUPPORTED";
/// Source and destination digests differ; the temp is never committed.
pub const VOLUME_MIGRATION_CHECKSUM_MISMATCH: &str = "VOLUME_MIGRATION_CHECKSUM_MISMATCH";
/// Commit failed and cleanup could not be confirmed. Terminal, operator
/// visible, never retried as an operation.
pub const VOLUME_MIGRATION_ROLLBACK_INCOMPLETE: &str = "VOLUME_MIGRATION_ROLLBACK_INCOMPLETE";
/// The copy is not ready (stord restarted/lost its session, or a stale row).
pub const VOLUME_MIGRATION_NOT_READY: &str = "VOLUME_MIGRATION_NOT_READY";
/// The destination export lacks fully-allocated capacity (§5.7.1).
pub const NFS_CAPACITY_EXHAUSTED: &str = "NFS_CAPACITY_EXHAUSTED";
/// The export identity observed at dispatch differs from the accepted one.
pub const NFS_EXPORT_IDENTITY_MISMATCH: &str = "NFS_EXPORT_IDENTITY_MISMATCH";

/// Fixed headroom added to the fully-allocated source size. A sparse source
/// is materialised by the copy (§5.7.1), so `available_bytes` must cover the
/// whole logical volume plus room for stord's temp metadata and the final
/// rename. This is deliberately conservative, not a watermark.
pub const NFS_MIGRATION_HEADROOM_BYTES: i64 = 64 * 1024 * 1024;

pub const PHASE_PENDING: &str = "pending";
pub const PHASE_COPYING: &str = "copying";
pub const PHASE_VERIFYING: &str = "verifying";
pub const PHASE_COMMITTING: &str = "committing";
pub const PHASE_COMPLETED: &str = "completed";
pub const PHASE_FAILED: &str = "failed";
pub const PHASE_ROLLED_BACK: &str = "rolled_back";

pub const TERMINAL_PHASES: [&str; 3] = [PHASE_COMPLETED, PHASE_FAILED, PHASE_ROLLED_BACK];

const LOCAL_SOURCE_CLASSES: [&str; 3] = ["local", "local-file", "localdisk"];

/// Caller-supplied accept-time fields. The CP fills the lease and export
/// identity itself; a caller can never name a path.
#[derive(Debug, Clone)]
pub struct NewVolumeMigration {
    pub volume_id: String,
    pub target_class: String,
    pub expected_generation: u64,
    pub requested_by: String,
    /// Optional portable-export linkage (`exports.export_id`). When omitted
    /// the fresh mount's canonical `(server, export_path)` identity must match
    /// exactly one registry row; ambiguity, unknown, disabled, stale and
    /// mismatched exports all fail closed.
    pub export_ref: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AcceptedVolumeMigration {
    pub operation_id: String,
    pub volume_id: String,
}

/// One durable journal row. `operation_id` is the CP operation and stord's
/// copy id (the agent derives it from the operation), so replay needs no
/// second identity.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct VolumeMigrationRow {
    pub operation_id: String,
    pub volume_id: String,
    pub node_id: String,
    pub source_class: String,
    pub target_class: String,
    pub expected_generation: i64,
    pub capacity_bytes: i64,
    pub phase: String,
    pub bytes_copied: i64,
    pub total_bytes: i64,
    pub source_digest: Option<String>,
    pub dest_digest: Option<String>,
    pub temp_locator: Option<String>,
    pub final_locator: Option<String>,
    pub nfs_mount_path: String,
    pub nfs_fsid: String,
    pub export_ref: String,
    pub export_identity: String,
    pub lease_epoch: Option<i64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub requested_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
    pub temp_destroyed_at: Option<String>,
}

impl VolumeMigrationRow {
    pub fn is_terminal(&self) -> bool {
        TERMINAL_PHASES.contains(&self.phase.as_str())
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct VolumePreflightRow {
    node_id: Option<String>,
    capacity_bytes: i64,
    storage_class: Option<String>,
    image_type: String,
    desired_generation: i64,
    attached_vm_id: Option<String>,
    desired_status: Option<String>,
    vm_runtime_status: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct ReapReport {
    pub stale_rows_terminalised: usize,
    pub temps_destroyed: usize,
}

fn precondition(code: &str, reason: impl Into<String>) -> ChvError {
    ChvError::Precondition {
        code: code.to_string(),
        reason: reason.into(),
    }
}

fn parse_volume(volume_id: &str) -> Result<ResourceId, ChvError> {
    ResourceId::new(volume_id.to_string()).map_err(|e| ChvError::InvalidArgument {
        field: "volume_id".to_string(),
        reason: e.to_string(),
    })
}

fn parse_node(node_id: &str) -> Result<NodeId, ChvError> {
    NodeId::new(node_id.to_string()).map_err(|e| ChvError::Internal {
        reason: format!("invalid node id {node_id}: {e}"),
    })
}

fn lease_error(volume_id: &str, error: VolumeLeaseError) -> ChvError {
    match error {
        VolumeLeaseError::Held { holder, epoch, .. } => ChvError::LeaseRefused {
            code: "NFS_LEASE_HELD".to_string(),
            volume_id: volume_id.to_string(),
            message: format!("volume is held by node {holder} at epoch {epoch}"),
        },
        VolumeLeaseError::Fenced { holder, epoch, .. } => ChvError::LeaseRefused {
            code: "NFS_LEASE_FENCED".to_string(),
            volume_id: volume_id.to_string(),
            message: format!("volume is fenced by node {holder} at epoch {epoch}"),
        },
        VolumeLeaseError::Suspect { holder, epoch, .. } => ChvError::LeaseRefused {
            code: "NFS_LEASE_SUSPECT".to_string(),
            volume_id: volume_id.to_string(),
            message: format!("volume authority held by node {holder} is suspect at epoch {epoch}"),
        },
        VolumeLeaseError::VolumeDeleting { .. } => precondition(
            VOLUME_MIGRATION_UNSUPPORTED,
            format!("volume {volume_id} is tombstoned for deletion"),
        ),
        VolumeLeaseError::NotFound { entity, id } => ChvError::NotFound {
            resource: entity.to_string(),
            id,
        },
        VolumeLeaseError::Invalid { reason } => ChvError::InvalidArgument {
            field: "lease".to_string(),
            reason,
        },
        other @ (VolumeLeaseError::Stale { .. }
        | VolumeLeaseError::NotPrepared { .. }
        | VolumeLeaseError::NotDestination { .. }
        | VolumeLeaseError::SourceNotStopped { .. }
        | VolumeLeaseError::Corrupt { .. }
        | VolumeLeaseError::Audit(_)
        | VolumeLeaseError::Database(_)) => ChvError::Internal {
            reason: format!("volume lease operation failed: {other}"),
        },
    }
}

struct ResolvedMigrationExport {
    export_ref: String,
    export_identity: String,
    record: NfsMountRecord,
}

fn map_export_resolve_error_for_migration(
    error: ExportResolveError,
    node_id: &str,
    surface: &str,
) -> ChvError {
    match error {
        ExportResolveError::Store(error) => ChvError::Internal {
            reason: format!(
                "failed to resolve migration export for node {node_id} on {surface}: {error}"
            ),
        },
        ExportResolveError::UnknownExport(_)
        | ExportResolveError::DisabledExport(_)
        | ExportResolveError::AmbiguousIdentity { .. } => ChvError::Precondition {
            code: error.code().to_string(),
            reason: error.to_string(),
        },
        ExportResolveError::Unavailable { code, message } => {
            if code == chv_controlplane_store::ExportUnavailableCode::NfsUidMismatch {
                ChvError::AccessDenied {
                    resource: format!("nfs export for node {node_id}"),
                    reason: message,
                }
            } else {
                ChvError::BackendUnavailable {
                    backend: "nfs".to_string(),
                    reason: message,
                }
            }
        }
    }
}

async fn resolve_migration_export(
    pool: &StorePool,
    node_id: &str,
    surface: &str,
    explicit_export_ref: Option<&str>,
) -> Result<ResolvedMigrationExport, ChvError> {
    let node = parse_node(node_id)?;
    let export_ref = match explicit_export_ref {
        Some(export_ref) => export_ref.trim().to_string(),
        None => {
            // Derive the portable linkage from the node's raw fresh mount
            // facts only. All placement checks (freshness, eligibility,
            // advertised class, canonical UID identity, enabled flag) are
            // then applied uniformly by the registry resolver below; the
            // legacy same-mount-path gate must not run ahead of it.
            let mount = chv_controlplane_store::NfsMountRepository::new(pool.clone())
                .get(&node)
                .await
                .map_err(|error| ChvError::Internal {
                    reason: format!(
                        "failed to read NFS mount facts for node {node_id} on {surface}: {error}"
                    ),
                })?
                .ok_or_else(|| ChvError::BackendUnavailable {
                    backend: "nfs".to_string(),
                    reason: format!(
                        "NFS_FACTS_STALE: node {node_id} has no NFS mount report for {surface}"
                    ),
                })?;
            let identity = ExportIdentity::parse_source(&mount.export_source).ok_or_else(|| {
                ChvError::Precondition {
                    code: "NFS_EXPORT_UNKNOWN".to_string(),
                    reason: format!(
                        "fresh mount source '{}' on node {node_id} has no canonical server:/path \
                         identity; register the export or pass export_ref",
                        mount.export_source
                    ),
                }
            })?;
            let matches: Vec<String> = StorageExportRepository::new(pool.clone())
                .list()
                .await
                .map_err(|error| ChvError::Internal {
                    reason: format!("failed to read export registry for {surface}: {error}"),
                })?
                .into_iter()
                .filter(|record| record.identity().as_ref() == Some(&identity))
                .map(|record| record.export_id)
                .collect();
            match matches.len() {
                0 => {
                    return Err(ChvError::Precondition {
                        code: "NFS_EXPORT_UNKNOWN".to_string(),
                        reason: format!(
                            "NFS_EXPORT_UNKNOWN: export identity {identity} mounted on node \
                             {node_id} is not registered"
                        ),
                    })
                }
                1 => matches.first().cloned().unwrap_or_default(),
                _ => {
                    return Err(ChvError::Precondition {
                        code: "NFS_EXPORT_IDENTITY_MISMATCH".to_string(),
                        reason: format!(
                            "NFS_EXPORT_IDENTITY_MISMATCH: export identity {identity} mounted on \
                             node {node_id} matches {} registry rows: {}",
                            matches.len(),
                            matches.join(", ")
                        ),
                    })
                }
            }
        }
    };
    let resolved = StorageExportRepository::new(pool.clone())
        .resolve_for_node_in_mode(&export_ref, &node, surface, ExportResolveMode::Placement)
        .await
        .map_err(|error| map_export_resolve_error_for_migration(error, node_id, surface))?;
    let identity = resolved
        .export
        .identity()
        .ok_or_else(|| ChvError::Precondition {
            code: "NFS_EXPORT_IDENTITY_MISMATCH".to_string(),
            reason: format!("export_ref '{export_ref}' has no canonical server:/path identity"),
        })?;
    // The resolver already compared the observed mount source with the
    // registry identity; keep an explicit check so a future resolver change
    // cannot silently accept a mismatched identity into the journal.
    if ExportIdentity::parse_source(&resolved.mount.export_source).as_ref() != Some(&identity) {
        return Err(ChvError::Precondition {
            code: "NFS_EXPORT_IDENTITY_MISMATCH".to_string(),
            reason: format!(
                "export_ref '{export_ref}' identity {identity} does not match the mount source \
                 '{}' on node {node_id}",
                resolved.mount.export_source
            ),
        });
    }
    Ok(ResolvedMigrationExport {
        export_ref: resolved.export.export_id,
        export_identity: identity.to_string(),
        record: resolved.mount,
    })
}

/// Read-only accept-time preflight (§5.7 step 1).
async fn preflight(
    pool: &StorePool,
    input: &NewVolumeMigration,
) -> Result<(VolumePreflightRow, ResolvedMigrationExport), ChvError> {
    if input.target_class.trim() != "nfs" {
        return Err(ChvError::Unimplemented {
            reason: format!(
                "{VOLUME_MIGRATION_UNSUPPORTED}: target class '{}' is not nfs",
                input.target_class
            ),
        });
    }
    let row = sqlx::query_as::<_, VolumePreflightRow>(
        r#"
        SELECT
            v.node_id,
            v.capacity_bytes,
            v.storage_class,
            v.image_type,
            vds.desired_generation,
            vds.attached_vm_id,
            vds.desired_status,
            (SELECT runtime_status FROM vm_observed_state
             WHERE vm_id = vds.attached_vm_id) AS vm_runtime_status
        FROM volumes v
        JOIN volume_desired_state vds ON vds.volume_id = v.volume_id
        WHERE v.volume_id = ?
        "#,
    )
    .bind(&input.volume_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!(
            "failed to read volume {} for migration preflight: {e}",
            input.volume_id
        ),
    })?
    .ok_or_else(|| ChvError::NotFound {
        resource: "volume".to_string(),
        id: input.volume_id.clone(),
    })?;

    if row.desired_status.as_deref() == Some("Deleting") {
        return Err(precondition(
            VOLUME_MIGRATION_UNSUPPORTED,
            format!("volume {} is tombstoned for deletion", input.volume_id),
        ));
    }
    let source_class = row
        .storage_class
        .as_deref()
        .unwrap_or(LOCAL_SOURCE_CLASSES[0]);
    if !LOCAL_SOURCE_CLASSES.contains(&source_class) {
        return Err(ChvError::Unimplemented {
            reason: format!(
                "{VOLUME_MIGRATION_UNSUPPORTED}: source class '{source_class}' is not a local class"
            ),
        });
    }
    if row.image_type != "raw" {
        return Err(ChvError::Unimplemented {
            reason: format!(
                "{VOLUME_MIGRATION_UNSUPPORTED}: source image type '{}' is not raw",
                row.image_type
            ),
        });
    }
    if row.attached_vm_id.is_some()
        || row
            .vm_runtime_status
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("Running"))
    {
        return Err(precondition(
            VOLUME_MIGRATION_SOURCE_BUSY,
            format!(
                "volume {} is attached; detach it (not merely stop the VM) before the offline copy",
                input.volume_id
            ),
        ));
    }
    if input.expected_generation == 0
        || i64::try_from(input.expected_generation).ok() != Some(row.desired_generation)
    {
        return Err(ChvError::StaleGeneration {
            resource: "volume".to_string(),
            id: input.volume_id.clone(),
            expected: row.desired_generation.to_string(),
            got: input.expected_generation.to_string(),
        });
    }
    let node_id = row.node_id.as_deref().ok_or_else(|| {
        precondition(
            VOLUME_MIGRATION_UNSUPPORTED,
            format!("volume {} has no placement node", input.volume_id),
        )
    })?;

    // A removed node can never accept a copy; checking here keeps the
    // journal transaction from inserting an operation the claim query would
    // refuse.
    let node_live: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM nodes WHERE node_id = ? AND removed_at IS NULL")
            .bind(node_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to check node {node_id} for migration: {e}"),
            })?;
    if node_live.is_none() {
        return Err(ChvError::NotFound {
            resource: "node".to_string(),
            id: node_id.to_string(),
        });
    }

    let resolved_export = resolve_migration_export(
        pool,
        node_id,
        "volume migration preflight",
        input.export_ref.as_deref(),
    )
    .await?;
    let record = &resolved_export.record;
    let requested = row
        .capacity_bytes
        .checked_add(NFS_MIGRATION_HEADROOM_BYTES)
        .ok_or_else(|| ChvError::Internal {
            reason: format!("capacity overflow for volume {}", input.volume_id),
        })?;
    if record.available_bytes < requested {
        return Err(ChvError::ResourceExhausted {
            reason: format!(
                "{NFS_CAPACITY_EXHAUSTED}: volume {} needs {requested} fully-allocated bytes \
(capacity {} + {NFS_MIGRATION_HEADROOM_BYTES} headroom) but the fresh export \
reports {} available",
                input.volume_id, row.capacity_bytes, record.available_bytes
            ),
        });
    }

    Ok((row, resolved_export))
}

/// Journal one operation and one `volume_migrations` row, then acquire the
/// destination `held` lease. Replays converge on the first operation.
pub async fn accept(
    pool: &StorePool,
    input: NewVolumeMigration,
) -> Result<AcceptedVolumeMigration, ChvError> {
    let (row, resolved_export) = preflight(pool, &input).await?;
    let node_id = row.node_id.clone().ok_or_else(|| ChvError::Internal {
        reason: "preflight returned a volume with no node".to_string(),
    })?;
    let record = resolved_export.record.clone();
    let source_class = row
        .storage_class
        .clone()
        .unwrap_or_else(|| LOCAL_SOURCE_CLASSES[0].to_string());
    // The key is scoped to the caller's generation, matching the lifecycle
    // journal's `{operation}:{node}:{resource}:{generation}` convention. A
    // terminal row (notably a failed copy whose rollback released the lease
    // and kept the source authoritative) gets a fresh attempt suffix so the
    // operator can retry the same intent without manufacturing a generation
    // bump; the partial unique index still admits only one live attempt.
    let base_key = format!(
        "migrate-volume-{}-{}",
        input.volume_id, input.expected_generation
    );

    // One BEGIN IMMEDIATE transaction: the non-terminal check, the
    // operation row, and the migration row commit together (step 2). The
    // partial unique index is the durable second guard.
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to begin migration journal transaction: {e}"),
        })?;

    // Replay: the same generation converges on the first operation while it
    // is live. A terminal row with the same intent generation is replaced by
    // a fresh attempt (the failed copy left the volume untouched).
    let existing: Option<(String, String, i64)> = sqlx::query_as(
        "SELECT o.operation_id, o.status, m.expected_generation \
FROM operations o JOIN volume_migrations m ON m.operation_id = o.operation_id \
WHERE o.idempotency_key = ?",
    )
    .bind(&base_key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read migration replay state: {e}"),
    })?;
    let idempotency_key = match existing {
        Some((operation_id, status, expected_generation)) => {
            let terminal = matches!(
                status.as_str(),
                "Succeeded" | "Failed" | "Rejected" | "Cancelled" | "Stale" | "Conflict"
            );
            if !terminal {
                tx.rollback().await.ok();
                return Ok(AcceptedVolumeMigration {
                    operation_id,
                    volume_id: input.volume_id,
                });
            }
            if expected_generation != i64::try_from(input.expected_generation).unwrap_or(-1) {
                tx.rollback().await.ok();
                return Err(ChvError::StaleGeneration {
                    resource: "volume".to_string(),
                    id: input.volume_id,
                    expected: expected_generation.to_string(),
                    got: input.expected_generation.to_string(),
                });
            }
            format!("{base_key}:attempt-{}", chv_common::gen_short_id())
        }
        None => base_key,
    };

    // A different (non-replayed) request while any attempt is live is the
    // contract's `VOLUME_MIGRATION_IN_PROGRESS`. This sits after the replay
    // lookup so an exact retry of the same intent returns its operation
    // instead of an error.
    let active: Option<String> = sqlx::query_scalar(
        "SELECT operation_id FROM volume_migrations \
WHERE volume_id = ? AND phase NOT IN ('completed','failed','rolled_back')",
    )
    .bind(&input.volume_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to check active volume migration: {e}"),
    })?;
    if let Some(existing) = active {
        tx.rollback().await.ok();
        return Err(precondition(
            VOLUME_MIGRATION_IN_PROGRESS,
            format!(
                "volume {} already has non-terminal migration {existing}",
                input.volume_id
            ),
        ));
    }

    // Re-validate the portability linkage inside the journaling transaction:
    // the registry or the node's fresh mount facts could have changed since
    // the preflight read. Unknown/disabled/ambiguous/mismatched exports fail
    // closed before any operation row is written.
    let node = parse_node(&node_id)?;
    let revalidated = StorageExportRepository::resolve_for_node_on_in_mode(
        &mut tx,
        &resolved_export.export_ref,
        &node,
        "volume migration accept",
        ExportResolveMode::Placement,
    )
    .await
    .map_err(|error| {
        map_export_resolve_error_for_migration(error, &node_id, "volume migration accept")
    });
    let revalidated = match revalidated {
        Ok(resolved) => resolved,
        Err(error) => {
            tx.rollback().await.ok();
            return Err(error);
        }
    };
    let revalidated_identity = revalidated.export.identity().map(|id| id.to_string());
    if revalidated_identity.as_deref() != Some(resolved_export.export_identity.as_str())
        || revalidated.mount.mount_path != record.mount_path
        || revalidated.mount.fsid != record.fsid
    {
        tx.rollback().await.ok();
        return Err(ChvError::Precondition {
            code: NFS_EXPORT_IDENTITY_MISMATCH.to_string(),
            reason: format!(
                "migration export for node {node_id} changed between preflight and journal: \
accepted identity {} fsid {}, now identity {:?} fsid {}",
                resolved_export.export_identity,
                record.fsid,
                revalidated_identity,
                revalidated.mount.fsid
            ),
        });
    }

    let operation_id = format!("MigrateVolume-{}", chv_common::gen_resource_id());
    let now = now_unix_ms();
    let inserted = sqlx::query(
        r#"
        INSERT INTO operations (
            operation_id, idempotency_key, resource_kind, resource_id,
            operation_type, status, requested_by, updated_by,
            desired_generation, observed_generation, correlation_id,
            requested_at, updated_at
        )
        SELECT ?1, ?2, 'volume', ?3, 'MigrateVolume', 'Accepted', ?4, NULL,
               ?5, NULL, ?6,
               strftime('%Y-%m-%dT%H:%M:%SZ', ?7 / 1000.0, 'unixepoch'),
               strftime('%Y-%m-%dT%H:%M:%SZ', ?7 / 1000.0, 'unixepoch')
        WHERE EXISTS (SELECT 1 FROM nodes WHERE node_id = ?8 AND removed_at IS NULL)
        "#,
    )
    .bind(&operation_id)
    .bind(&idempotency_key)
    .bind(&input.volume_id)
    .bind(&input.requested_by)
    .bind(i64::try_from(input.expected_generation).unwrap_or(1))
    .bind("to_class=nfs")
    .bind(now)
    .bind(&node_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to journal MigrateVolume operation: {e}"),
    })?;
    if inserted.rows_affected() == 0 {
        tx.rollback().await.ok();
        return Err(ChvError::NotFound {
            resource: "node".to_string(),
            id: node_id,
        });
    }

    sqlx::query(
        r#"
        INSERT INTO volume_migrations (
            operation_id, volume_id, node_id, source_class, target_class,
            expected_generation, capacity_bytes, phase, nfs_mount_path,
            nfs_fsid, export_ref, export_identity, requested_by, created_at, updated_at
        ) VALUES (
            ?1, ?2, ?3, ?4, 'nfs', ?5, ?6, 'pending', ?7, ?8, ?9, ?10, ?11,
            strftime('%Y-%m-%dT%H:%M:%SZ','now'),
            strftime('%Y-%m-%dT%H:%M:%SZ','now')
        )
        "#,
    )
    .bind(&operation_id)
    .bind(&input.volume_id)
    .bind(&node_id)
    .bind(&source_class)
    .bind(i64::try_from(input.expected_generation).unwrap_or(1))
    .bind(row.capacity_bytes)
    .bind(&record.mount_path)
    .bind(&record.fsid)
    .bind(&resolved_export.export_ref)
    .bind(&resolved_export.export_identity)
    .bind(&input.requested_by)
    .execute(&mut *tx)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to journal volume_migrations row: {e}"),
    })?;

    tx.commit().await.map_err(|e| ChvError::Internal {
        reason: format!("failed to commit migration journal: {e}"),
    })?;

    // Step 3: reserve the destination write authority. The CP row is the
    // sole arbiter; the export witness is a fence. There is no
    // handoff_prepared ticket because nothing boots on the destination.
    let volume = parse_volume(&input.volume_id)?;
    match VolumeLeaseRepository::new(pool.clone())
        .acquire(&volume, &node, &operation_id, LeasePurpose::Write, now)
        .await
    {
        Ok(lease) => {
            sqlx::query(
                "UPDATE volume_migrations SET lease_epoch = ?, updated_at = \
strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE operation_id = ?",
            )
            .bind(i64::try_from(lease.epoch).unwrap_or(0))
            .bind(&operation_id)
            .execute(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to record migration lease epoch: {e}"),
            })?;
            info!(
                operation_id = %operation_id,
                volume_id = %input.volume_id,
                node_id = %node_id,
                epoch = lease.epoch,
                "volume migration journaled and destination lease held"
            );
        }
        Err(error) => {
            let mapped = lease_error(&input.volume_id, error);
            let code = match &mapped {
                ChvError::LeaseRefused { code, .. } => code.clone(),
                ChvError::Precondition { code, .. } => code.clone(),
                _ => "NFS_LEASE_UNAVAILABLE".to_string(),
            };
            fail_migration(
                pool,
                &operation_id,
                PHASE_FAILED,
                &code,
                &mapped.to_string(),
            )
            .await?;
            return Err(mapped);
        }
    }

    Ok(AcceptedVolumeMigration {
        operation_id,
        volume_id: input.volume_id,
    })
}

pub async fn load(
    pool: &StorePool,
    operation_id: &str,
) -> Result<Option<VolumeMigrationRow>, ChvError> {
    sqlx::query_as::<_, VolumeMigrationRow>(
        "SELECT * FROM volume_migrations WHERE operation_id = ?",
    )
    .bind(operation_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read volume migration {operation_id}: {e}"),
    })
}

/// A non-terminal migration for `volume_id`, if any. Used by attach/start
/// guards and by the BFF.
pub async fn active_for_volume(
    pool: &StorePool,
    volume_id: &str,
) -> Result<Option<VolumeMigrationRow>, ChvError> {
    sqlx::query_as::<_, VolumeMigrationRow>(
        "SELECT * FROM volume_migrations \
WHERE volume_id = ? AND phase NOT IN ('completed','failed','rolled_back')",
    )
    .bind(volume_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read active migration for {volume_id}: {e}"),
    })
}

/// The most recent migration for `volume_id`, terminal or not (BFF status).
pub async fn latest_for_volume(
    pool: &StorePool,
    volume_id: &str,
) -> Result<Option<VolumeMigrationRow>, ChvError> {
    sqlx::query_as::<_, VolumeMigrationRow>(
        "SELECT * FROM volume_migrations WHERE volume_id = ? \
ORDER BY created_at DESC, operation_id DESC LIMIT 1",
    )
    .bind(volume_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read latest migration for {volume_id}: {e}"),
    })
}

/// One specific migration row by operation id (CLI `--wait` polls by id so a
/// later attempt for the same volume cannot hijack the observation).
pub async fn load_for_operation(
    pool: &StorePool,
    operation_id: &str,
) -> Result<Option<VolumeMigrationRow>, ChvError> {
    load(pool, operation_id).await
}

/// Attach guard (D-E08-6): an active copy owns the volume.
pub async fn ensure_no_active(pool: &StorePool, volume_id: &str) -> Result<(), ChvError> {
    if let Some(row) = active_for_volume(pool, volume_id).await? {
        return Err(precondition(
            VOLUME_MIGRATION_IN_PROGRESS,
            format!(
                "volume {volume_id} has a non-terminal migration {} ({})",
                row.operation_id, row.phase
            ),
        ));
    }
    Ok(())
}

/// Start guard: a VM may not start while any of its attached volumes is
/// mid-copy. A migration requires detachment, so this is defense in depth
/// against a racing re-attach.
pub async fn ensure_vm_volumes_not_migrating(
    pool: &StorePool,
    vm_id: &str,
) -> Result<(), ChvError> {
    let operation: Option<(String, String)> = sqlx::query_as(
        "SELECT m.operation_id, m.volume_id FROM volume_migrations m \
JOIN volume_desired_state vds ON vds.volume_id = m.volume_id \
WHERE vds.attached_vm_id = ? \
AND m.phase NOT IN ('completed','failed','rolled_back') \
LIMIT 1",
    )
    .bind(vm_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to check VM {vm_id} volume migrations: {e}"),
    })?;
    if let Some((operation_id, volume_id)) = operation {
        return Err(precondition(
            VOLUME_MIGRATION_IN_PROGRESS,
            format!("VM {vm_id} has volume {volume_id} in non-terminal migration {operation_id}"),
        ));
    }
    Ok(())
}

/// Start (or idempotently replay) the stord copy on the copying node.
///
/// The dispatch arm calls this once; progress, verification, and commit are
/// advanced by [`advance`] on later ticks so a multi-hour copy never holds
/// the operation-claim loop.
pub async fn start(
    pool: &StorePool,
    node_client_pool: &NodeClientPool,
    agent_transport: &AgentTransportConfig,
    operation_id: &str,
) -> Result<(), ChvError> {
    let mut row = load(pool, operation_id)
        .await?
        .ok_or_else(|| ChvError::NotFound {
            resource: "volume_migration".to_string(),
            id: operation_id.to_string(),
        })?;
    if row.is_terminal() {
        return Ok(());
    }
    // A row past verification must not re-enter the copy RPC: stord's copy
    // may already be `Completed`, and re-issuing it here could regress the
    // journal to `copying`. `advance` owns the idempotent commit replay.
    if row.phase == PHASE_COMMITTING {
        return Ok(());
    }

    // Re-resolve the journaled portable export linkage. Unknown, disabled,
    // ambiguous and identity-mismatched exports are terminal fail-closed
    // refusals; a stale/unmounted fresh mount or a missing fact report stays
    // retryable so the operator can recover the node's facts.
    let node = parse_node(&row.node_id)?;
    let resolved = StorageExportRepository::new(pool.clone())
        .resolve_for_node_in_mode(
            &row.export_ref,
            &node,
            "volume migration dispatch",
            ExportResolveMode::Placement,
        )
        .await;
    let resolved = match resolved {
        Ok(resolved) => resolved,
        Err(error) => match error {
            ExportResolveError::Store(error) => {
                return Err(ChvError::Internal {
                    reason: format!(
                        "failed to resolve migration export_ref '{}' for node {}: {error}",
                        row.export_ref, row.node_id
                    ),
                });
            }
            ExportResolveError::UnknownExport(_)
            | ExportResolveError::DisabledExport(_)
            | ExportResolveError::AmbiguousIdentity { .. } => {
                let code = error.code().to_string();
                let mut client = connect_row(pool, node_client_pool, agent_transport, &row).await;
                return terminal_failure(
                    pool,
                    client.as_mut(),
                    &row,
                    &code,
                    &error.to_string(),
                    true,
                    TerminalOutcome::RolledBack,
                )
                .await;
            }
            ExportResolveError::Unavailable { code, message } => {
                if code == chv_controlplane_store::ExportUnavailableCode::NfsUidMismatch {
                    let mut client =
                        connect_row(pool, node_client_pool, agent_transport, &row).await;
                    return terminal_failure(
                        pool,
                        client.as_mut(),
                        &row,
                        code.as_str(),
                        &message,
                        true,
                        TerminalOutcome::RolledBack,
                    )
                    .await;
                }
                return Err(ChvError::BackendUnavailable {
                    backend: "nfs".to_string(),
                    reason: message,
                });
            }
        },
    };
    let record = resolved.mount;
    let resolved_identity = resolved.export.identity().map(|id| id.to_string());
    if resolved_identity.as_deref() != Some(row.export_identity.as_str())
        || record.mount_path != row.nfs_mount_path
        || record.fsid != row.nfs_fsid
    {
        let mut client = connect_row(pool, node_client_pool, agent_transport, &row).await;
        return terminal_failure(
            pool,
            client.as_mut(),
            &row,
            NFS_EXPORT_IDENTITY_MISMATCH,
            &format!(
                "export identity changed since accept: export_ref '{}' now resolves to \
identity {} fsid {} (accepted identity {} fsid {}); refusing to copy",
                row.export_ref,
                resolved_identity.as_deref().unwrap_or("<none>"),
                record.fsid,
                row.export_identity,
                row.nfs_fsid
            ),
            true,
            TerminalOutcome::RolledBack,
        )
        .await;
    }
    let requested = row
        .capacity_bytes
        .checked_add(NFS_MIGRATION_HEADROOM_BYTES)
        .ok_or_else(|| ChvError::Internal {
            reason: "capacity overflow".to_string(),
        })?;
    if record.available_bytes < requested {
        let mut client = connect_row(pool, node_client_pool, agent_transport, &row).await;
        return terminal_failure(
            pool,
            client.as_mut(),
            &row,
            NFS_CAPACITY_EXHAUSTED,
            &format!(
                "export reports {} available, need {requested}",
                record.available_bytes
            ),
            true,
            TerminalOutcome::RolledBack,
        )
        .await;
    }

    let lease = match converge_migration_lease(pool, &row).await {
        Ok(lease) => {
            row.lease_epoch = i64::try_from(lease.lease_epoch).ok();
            lease
        }
        Err(error)
            if matches!(
                error,
                ChvError::LeaseRefused { .. }
                    | ChvError::Precondition { .. }
                    | ChvError::InvalidArgument { .. }
            ) =>
        {
            let code = error_code(&error, VOLUME_MIGRATION_NOT_READY);
            let mut client = connect_row(pool, node_client_pool, agent_transport, &row).await;
            return terminal_failure(
                pool,
                client.as_mut(),
                &row,
                &code,
                &error.to_string(),
                true,
                TerminalOutcome::RolledBack,
            )
            .await;
        }
        Err(error) => return Err(error),
    };
    let node_repo = NodeRepository::new(pool.clone());
    let resolved = resolve_node_endpoint(&node_repo, agent_transport, &row.node_id).await?;
    let mut client = node_client_pool
        .get_or_connect(&row.node_id, &resolved)
        .await?;
    match client
        .migrate_volume(
            &row.node_id,
            &row.volume_id,
            &row.operation_id,
            &row.source_class,
            &row.target_class,
            &row.nfs_mount_path,
            &row.nfs_fsid,
            lease,
            u64::try_from(row.capacity_bytes).unwrap_or(0),
            row.requested_by.as_deref(),
        )
        .await
    {
        Ok(_) => {
            sqlx::query(
                "UPDATE volume_migrations SET phase = ?2, updated_at = \
strftime('%Y-%m-%dT%H:%M:%SZ','now') \
WHERE operation_id = ?1 AND phase NOT IN ('completed','failed','rolled_back')",
            )
            .bind(&row.operation_id)
            .bind(PHASE_COPYING)
            .execute(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to record copy start: {e}"),
            })?;
            info!(
                operation_id = %row.operation_id,
                volume_id = %row.volume_id,
                "volume copy dispatched to stord"
            );
            Ok(())
        }
        Err(error) if is_terminal_dispatch_error(&error) => {
            let code = error_code(&error, VOLUME_MIGRATION_NOT_READY);
            terminal_failure(
                pool,
                Some(&mut client),
                &row,
                &code,
                &error.to_string(),
                true,
                TerminalOutcome::RolledBack,
            )
            .await
        }
        Err(error) => Err(error),
    }
}

fn is_terminal_dispatch_error(error: &ChvError) -> bool {
    matches!(
        error,
        ChvError::Precondition { .. }
            | ChvError::InvalidArgument { .. }
            | ChvError::Unimplemented { .. }
            | ChvError::LeaseRefused { .. }
            | ChvError::ResourceExhausted { .. }
    )
}

fn error_code(error: &ChvError, fallback: &str) -> String {
    match error {
        ChvError::Precondition { code, .. } => code.clone(),
        ChvError::LeaseRefused { code, .. } => code.clone(),
        _ => fallback.to_string(),
    }
}

async fn converge_migration_lease(
    pool: &StorePool,
    row: &VolumeMigrationRow,
) -> Result<proto::VolumeMigrationLease, ChvError> {
    let volume = parse_volume(&row.volume_id)?;
    let node = parse_node(&row.node_id)?;
    let repo = VolumeLeaseRepository::new(pool.clone());
    let now = now_unix_ms();
    // `acquire` is the single serialized authority operation: no live row
    // creates the next epoch for this operation, the same owner renews its
    // existing epoch, another live owner is `Held`, and fenced/suspect rows
    // refuse. This is what closes the accept-crash window between journal
    // commit and lease acquisition without bypassing single-writer authority.
    let lease = repo
        .acquire(&volume, &node, &row.operation_id, LeasePurpose::Write, now)
        .await
        .map_err(|error| lease_error(&row.volume_id, error))?;
    if lease.owner_node_id != node || lease.operation_id != row.operation_id {
        return Err(ChvError::LeaseRefused {
            code: "NFS_LEASE_HELD".to_string(),
            volume_id: row.volume_id.clone(),
            message: format!(
                "volume {} lease epoch {} is held by node {} for operation '{}'",
                row.volume_id, lease.epoch, lease.owner_node_id, lease.operation_id
            ),
        });
    }
    let epoch = i64::try_from(lease.epoch).map_err(|_| ChvError::Internal {
        reason: format!("lease epoch {} does not fit the store", lease.epoch),
    })?;
    if row.lease_epoch != Some(epoch) {
        sqlx::query(
            "UPDATE volume_migrations SET lease_epoch = ?2, updated_at = \
strftime('%Y-%m-%dT%H:%M:%SZ','now') \
WHERE operation_id = ?1 AND phase NOT IN ('completed','failed','rolled_back')",
        )
        .bind(&row.operation_id)
        .bind(epoch)
        .execute(pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to record migration lease epoch: {e}"),
        })?;
        info!(
            operation_id = %row.operation_id,
            volume_id = %row.volume_id,
            node_id = %row.node_id,
            epoch = lease.epoch,
            "converged volume migration lease epoch"
        );
    }
    Ok(proto::VolumeMigrationLease {
        lease_epoch: lease.epoch,
        lease_holder_node_id: lease.owner_node_id.to_string(),
        lease_operation_id: lease.operation_id,
        lease_expires_unix_ms: lease.expires_unix_ms,
    })
}

/// Advance one non-terminal row. Called for every in-flight migration on
/// each orchestrator tick. Idempotent: a restart re-polls and re-commits
/// safely; the locator swap only bumps the generation on the first winning
/// update.
pub async fn advance(
    pool: &StorePool,
    node_client_pool: &NodeClientPool,
    agent_transport: &AgentTransportConfig,
    operation_id: &str,
) -> Result<(), ChvError> {
    let row = match load(pool, operation_id).await? {
        Some(row) => row,
        None => return Ok(()),
    };
    if row.is_terminal() {
        return Ok(());
    }

    if row.phase == PHASE_PENDING {
        // The claim/dispatch path marked the operation Running but the row
        // transition was interrupted. Replay the idempotent start.
        return start(pool, node_client_pool, agent_transport, operation_id).await;
    }

    // Deterministically converge destination lease authority before resolving
    // or connecting the node client. A journaled row whose accept crashed
    // before lease acquisition has `lease_epoch = NULL`; acquire creates the
    // epoch now even if the agent is unreachable. A live holder on another
    // node stays refused (no second copy), and fenced/suspect rows fail
    // closed. This also runs for `committing`: a commit retry must renew and
    // re-validate the lease (including fenced/suspect/foreign authority)
    // rather than dispatching rename under an expired or stolen epoch.
    let mut row = row;
    if let Err(error) = converge_migration_lease(pool, &row).await {
        if matches!(
            error,
            ChvError::LeaseRefused { .. }
                | ChvError::Precondition { .. }
                | ChvError::InvalidArgument { .. }
        ) {
            let code = error_code(&error, VOLUME_MIGRATION_NOT_READY);
            let mut client = connect_row(pool, node_client_pool, agent_transport, &row).await;
            let (cleanup_temp, outcome) = if row.phase == PHASE_COMMITTING {
                // A committing row may already have renamed the temp to the
                // final. Do not destroy artifacts or claim a clean rollback
                // after a commit attempt; fail closed and leave cleanup to
                // the operator/reaper.
                (false, TerminalOutcome::Failed)
            } else {
                (true, TerminalOutcome::RolledBack)
            };
            return terminal_failure(
                pool,
                client.as_mut(),
                &row,
                &code,
                &error.to_string(),
                cleanup_temp,
                outcome,
            )
            .await;
        }
        return Err(error);
    } else {
        // Reload the persisted lease epoch so any later terminal cleanup
        // releases the epoch this tick converged, not a stale accept-time
        // snapshot.
        if let Some(reloaded) = load(pool, &row.operation_id).await? {
            row = reloaded;
        }
    }

    if row.phase == PHASE_COMMITTING {
        let node_repo = NodeRepository::new(pool.clone());
        let resolved = resolve_node_endpoint(&node_repo, agent_transport, &row.node_id).await?;
        let mut client = node_client_pool
            .get_or_connect(&row.node_id, &resolved)
            .await?;
        return finish_commit(pool, &mut client, &row).await;
    }

    let node_repo = NodeRepository::new(pool.clone());
    let resolved = resolve_node_endpoint(&node_repo, agent_transport, &row.node_id).await?;
    let mut client = node_client_pool
        .get_or_connect(&row.node_id, &resolved)
        .await?;

    let status = client
        .get_volume_migration_status(&row.node_id, &row.volume_id, &row.operation_id)
        .await?;

    // A stord restart loses the in-memory copy session. The source is still
    // authoritative and the temp (if any) is reclaimed by the reaper.
    if status.error_code == VOLUME_MIGRATION_NOT_READY
        || status.error_code == "VOLUME_MIGRATION_NOT_FOUND"
    {
        return terminal_failure(
            pool,
            Some(&mut client),
            &row,
            VOLUME_MIGRATION_NOT_READY,
            &status.error_message,
            true,
            TerminalOutcome::RolledBack,
        )
        .await;
    }

    match status.phase.to_ascii_lowercase().as_str() {
        "pending" | "copying" | "verifying" => {
            let phase = if status.phase.eq_ignore_ascii_case("verifying") {
                PHASE_VERIFYING
            } else {
                PHASE_COPYING
            };
            sqlx::query(
                r#"
                UPDATE volume_migrations SET
                    phase = ?2,
                    bytes_copied = ?3,
                    total_bytes = ?4,
                    source_digest = COALESCE(?5, source_digest),
                    dest_digest = COALESCE(?6, dest_digest),
                    temp_locator = COALESCE(?7, temp_locator),
                    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
                WHERE operation_id = ?1
                  AND phase NOT IN ('completed','failed','rolled_back')
                "#,
            )
            .bind(&row.operation_id)
            .bind(phase)
            .bind(i64::try_from(status.bytes_copied).unwrap_or(0))
            .bind(i64::try_from(status.total_bytes).unwrap_or(0))
            .bind(non_empty(&status.source_digest))
            .bind(non_empty(&status.dest_digest))
            .bind(non_empty(&status.temp_locator))
            .execute(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to record copy progress: {e}"),
            })?;
            // The copy lease was refreshed by `converge_migration_lease`
            // above; the row remains the authority arbiter through commit.
            Ok(())
        }
        "completed" => {
            // Step 5: the CP compares the two node-attested digests. Equal
            // size is not evidence.
            let source = status.source_digest.trim();
            let dest = status.dest_digest.trim();
            if source.is_empty() || dest.is_empty() || source != dest {
                return terminal_failure(
                    pool,
                    Some(&mut client),
                    &row,
                    VOLUME_MIGRATION_CHECKSUM_MISMATCH,
                    &format!(
                        "source/destination digests differ or are missing (source {:?}, dest {:?})",
                        source, dest
                    ),
                    // A mismatch quarantines the temp; it is never renamed.
                    // Leave it for the reaper's grace-window cleanup.
                    false,
                    TerminalOutcome::Failed,
                )
                .await;
            }
            sqlx::query(
                r#"
                UPDATE volume_migrations SET
                    phase = ?2,
                    bytes_copied = ?3,
                    total_bytes = ?4,
                    source_digest = ?5,
                    dest_digest = ?6,
                    temp_locator = COALESCE(?7, temp_locator),
                    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
                WHERE operation_id = ?1
                  AND phase NOT IN ('completed','failed','rolled_back')
                "#,
            )
            .bind(&row.operation_id)
            .bind(PHASE_COMMITTING)
            .bind(i64::try_from(status.bytes_copied).unwrap_or(0))
            .bind(i64::try_from(status.total_bytes).unwrap_or(0))
            .bind(source)
            .bind(dest)
            .bind(non_empty(&status.temp_locator))
            .execute(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to record verified copy: {e}"),
            })?;
            // Re-read the row so the commit uses the just-recorded digests
            // and temp locator.
            let updated =
                load(pool, &row.operation_id)
                    .await?
                    .ok_or_else(|| ChvError::Internal {
                        reason: "migration row vanished after verification".to_string(),
                    })?;
            finish_commit(pool, &mut client, &updated).await
        }
        "failed" => {
            let code = if status.error_code.is_empty() {
                VOLUME_MIGRATION_NOT_READY.to_string()
            } else {
                status.error_code.clone()
            };
            // A checksum failure is quarantined like the CP-observed
            // mismatch; every other stord failure may reclaim its temp.
            let cleanup = code != VOLUME_MIGRATION_CHECKSUM_MISMATCH;
            terminal_failure(
                pool,
                Some(&mut client),
                &row,
                &code,
                &status.error_message,
                cleanup,
                TerminalOutcome::Failed,
            )
            .await
        }
        "rolledback" | "rolled_back" => {
            terminal_failure(
                pool,
                Some(&mut client),
                &row,
                VOLUME_MIGRATION_NOT_READY,
                "stord reported the copy rolled back",
                true,
                TerminalOutcome::RolledBack,
            )
            .await
        }
        other => Err(ChvError::Internal {
            reason: format!(
                "unexpected volume copy phase {other:?} for operation {}",
                row.operation_id
            ),
        }),
    }
}

async fn finish_commit(
    pool: &StorePool,
    client: &mut crate::node_client::NodeClient,
    row: &VolumeMigrationRow,
) -> Result<(), ChvError> {
    let commit = match client
        .commit_volume_migration(
            &row.node_id,
            &row.volume_id,
            &row.operation_id,
            &row.nfs_mount_path,
            &row.nfs_fsid,
            row.temp_locator.as_deref().unwrap_or(""),
            row.dest_digest.as_deref().unwrap_or(""),
        )
        .await
    {
        Ok(commit) => commit,
        Err(error) if is_terminal_dispatch_error(&error) => {
            let code = error_code(&error, VOLUME_MIGRATION_ROLLBACK_INCOMPLETE);
            // A checksum refusal/recovery mismatch must retain both the
            // possibly-verified temp and the mismatching final for operator
            // inspection; never turn it into a destructive cleanup.
            let cleanup_temp = code != VOLUME_MIGRATION_CHECKSUM_MISMATCH;
            return terminal_failure(
                pool,
                Some(client),
                row,
                &code,
                &error.to_string(),
                cleanup_temp,
                TerminalOutcome::Failed,
            )
            .await;
        }
        Err(error) => return Err(error),
    };

    // Step 6: one transaction switches the class/format/migratable and
    // bumps the desired generation. The volume id does not change.
    if let Err(error) = swap_volume_locator(pool, row, &commit.final_locator).await {
        let code = error_code(&error, VOLUME_MIGRATION_ROLLBACK_INCOMPLETE);
        // The bytes were already committed to the final locator by stord.
        // Journal that fact before terminalising so the preserved artifact is
        // visible to the operator/reaper, and close the copy session fence
        // best-effort. Do not run temp-destroy cleanup here: the temp was
        // consumed by the rename and must not be reported as reclaimed.
        let mut failed_row = row.clone();
        failed_row.final_locator = Some(commit.final_locator.clone());
        if let Err(record_error) =
            record_committed_final_locator(pool, &row.operation_id, &commit.final_locator).await
        {
            warn!(
                operation_id = %row.operation_id,
                error = %record_error,
                "failed to journal the preserved committed final locator"
            );
        }
        if let Err(close_error) = client
            .close_volume_migration(&row.node_id, &row.volume_id, &row.operation_id)
            .await
        {
            warn!(
                operation_id = %row.operation_id,
                error = %close_error,
                "failed to close the copy session after a refused locator swap; reaper will retry"
            );
        }
        return terminal_failure(
            pool,
            None,
            &failed_row,
            &code,
            &error.to_string(),
            false,
            TerminalOutcome::Failed,
        )
        .await;
    }

    // Close the stord session only after the locator switch. If this fails,
    // the row stays `committing`, the session keeps fencing a racing
    // attach, and the next tick retries commit (idempotent) + close.
    if let Err(error) = client
        .close_volume_migration(&row.node_id, &row.volume_id, &row.operation_id)
        .await
    {
        return Err(ChvError::BackendUnavailable {
            backend: "agent".to_string(),
            reason: format!(
                "locator switched but the copy session could not be closed (will retry): {error}"
            ),
        });
    }

    complete_migration(pool, &row.operation_id).await
}

/// Record a committed final locator when the post-rename CP swap failed. The
/// final artifact is preserved (never deleted) and the journal now names it so
/// the operator and reaper see the preserved verified copy.
async fn record_committed_final_locator(
    pool: &StorePool,
    operation_id: &str,
    final_locator: &str,
) -> Result<(), ChvError> {
    sqlx::query(
        "UPDATE volume_migrations SET final_locator = COALESCE(final_locator, ?2), \
updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
WHERE operation_id = ?1 AND phase NOT IN ('completed','failed','rolled_back')",
    )
    .bind(operation_id)
    .bind(final_locator)
    .execute(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to record committed final locator: {e}"),
    })?;
    Ok(())
}

/// Step 6's single transaction: switch the locator class/format/migratable,
/// bump the desired generation exactly once, and journal the committed final
/// locator with the compared digests.
///
/// A replay after a crash finds the volume already `nfs`/`raw`/`migratable`
/// and must not manufacture a second generation. Any other pre-commit class
/// state is `VOLUME_MIGRATION_ROLLBACK_INCOMPLETE` (the bytes were committed
/// to the export but the control plane refuses to claim the swap).
type CommittedVolumeState = (Option<String>, String, i64, Option<String>, Option<String>);

async fn swap_volume_locator(
    pool: &StorePool,
    row: &VolumeMigrationRow,
    final_locator: &str,
) -> Result<(), ChvError> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to begin locator swap: {e}"),
        })?;
    if let Some(existing_final) = row.final_locator.as_deref() {
        if existing_final != final_locator {
            tx.rollback().await.ok();
            return Err(precondition(
                VOLUME_MIGRATION_ROLLBACK_INCOMPLETE,
                format!(
                    "volume {} already recorded committed final locator '{}', not '{}'",
                    row.volume_id, existing_final, final_locator
                ),
            ));
        }
    }
    let changed = sqlx::query(
        r#"
        UPDATE volumes SET
            storage_class = 'nfs',
            image_type = 'raw',
            migratable = 1,
            export_ref = ?2,
            updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
        WHERE volume_id = ?1
          AND COALESCE(storage_class, 'local') IN ('local','local-file','localdisk')
        "#,
    )
    .bind(&row.volume_id)
    .bind(&row.export_ref)
    .execute(&mut *tx)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to switch volume class: {e}"),
    })?;
    if changed.rows_affected() > 0 {
        // Only the first winning swap bumps the generation; a replay after
        // a crash must not manufacture another generation.
        sqlx::query(
            r#"
            UPDATE volume_desired_state SET
                desired_generation = MAX(desired_generation, ?2) + 1,
                updated_by = 'volume-migration',
                updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
            WHERE volume_id = ?1
            "#,
        )
        .bind(&row.volume_id)
        .bind(row.expected_generation)
        .execute(&mut *tx)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to bump volume generation after migration: {e}"),
        })?;
        info!(
            operation_id = %row.operation_id,
            volume_id = %row.volume_id,
            old_class = %row.source_class,
            "volume locator switched to nfs"
        );
    } else {
        let current: Option<CommittedVolumeState> = sqlx::query_as(
            "SELECT storage_class, image_type, migratable, export_ref, \
(SELECT final_locator FROM volume_migrations WHERE operation_id = ?2) \
FROM volumes WHERE volume_id = ?1",
        )
        .bind(&row.volume_id)
        .bind(&row.operation_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to verify the locator swap: {e}"),
        })?;
        match current {
            Some((Some(class), image_type, migratable, export_ref, recorded_final))
                if class == "nfs"
                    && image_type == "raw"
                    && migratable != 0
                    && export_ref.as_deref() == Some(row.export_ref.as_str())
                    && recorded_final.as_deref() == Some(final_locator) => {}
            other => {
                tx.rollback().await.ok();
                return Err(precondition(
                    VOLUME_MIGRATION_ROLLBACK_INCOMPLETE,
                    format!(
                        "volume {} was not in the accepted local raw state at commit (found {other:?}, expected export_ref '{}', final '{}')",
                        row.volume_id, row.export_ref, final_locator
                    ),
                ));
            }
        }
    }

    sqlx::query(
        "UPDATE volume_migrations SET phase = ?2, final_locator = ?3, \
source_digest = COALESCE(source_digest, ?4), \
dest_digest = COALESCE(dest_digest, ?5), \
updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
WHERE operation_id = ?1 AND phase NOT IN ('completed','failed','rolled_back')",
    )
    .bind(&row.operation_id)
    .bind(PHASE_COMMITTING)
    .bind(final_locator)
    .bind(row.source_digest.as_deref())
    .bind(row.dest_digest.as_deref())
    .execute(&mut *tx)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to record the committed locator: {e}"),
    })?;
    tx.commit().await.map_err(|e| ChvError::Internal {
        reason: format!("failed to commit the locator swap: {e}"),
    })
}

fn non_empty(value: &str) -> Option<&str> {
    if value.trim().is_empty() {
        None
    } else {
        Some(value)
    }
}

async fn complete_migration(pool: &StorePool, operation_id: &str) -> Result<(), ChvError> {
    sqlx::query(
        "UPDATE volume_migrations SET phase = 'completed', \
completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
WHERE operation_id = ? AND phase NOT IN ('completed','failed','rolled_back')",
    )
    .bind(operation_id)
    .execute(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to complete volume migration row: {e}"),
    })?;
    sqlx::query(
        "UPDATE operations SET status = 'Succeeded', updated_by = 'volume-migration', \
completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
WHERE operation_id = ? AND status IN ('Pending','Accepted','Running','RetryPending')",
    )
    .bind(operation_id)
    .execute(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to complete MigrateVolume operation: {e}"),
    })?;
    info!(operation_id, "offline volume migration completed");
    Ok(())
}

/// How a non-committed copy should be recorded when its rollback finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalOutcome {
    /// The copy failed and the source remains authoritative.
    Failed,
    /// A pre-commit cancel/error cleaned up cleanly: §5.7 step 7 names this
    /// `rolled_back`, distinct from a checksum quarantine or an incomplete
    /// commit rollback.
    RolledBack,
}

/// Terminalise a row/operation. `cleanup_temp` controls whether the temp is
/// destroyed immediately; a checksum mismatch is quarantined for the
/// reaper instead.
async fn terminal_failure(
    pool: &StorePool,
    mut client: Option<&mut crate::node_client::NodeClient>,
    row: &VolumeMigrationRow,
    code: &str,
    message: &str,
    cleanup_temp: bool,
    outcome: TerminalOutcome,
) -> Result<(), ChvError> {
    if let Some(client) = client.as_mut() {
        if let Err(error) = client
            .cancel_volume_migration(&row.node_id, &row.volume_id, &row.operation_id)
            .await
        {
            warn!(
                operation_id = %row.operation_id,
                error = %error,
                "failed to cancel the volume copy while rolling back; destroy will be retried"
            );
        }
    }

    let mut cleanup_code = code.to_string();
    let mut cleanup_message = message.to_string();
    let mut temp_destroyed = false;
    if cleanup_temp {
        if let Some(temp) = row.temp_locator.as_deref().filter(|t| !t.is_empty()) {
            if let Some(client) = client.as_mut() {
                match client
                    .destroy_volume_migration(
                        &row.node_id,
                        &row.volume_id,
                        &row.operation_id,
                        &row.nfs_mount_path,
                        &row.nfs_fsid,
                        temp,
                    )
                    .await
                {
                    Ok(_) => temp_destroyed = true,
                    Err(error) => {
                        cleanup_code = VOLUME_MIGRATION_ROLLBACK_INCOMPLETE.to_string();
                        let temp_name = owner_locator_basename(Some(temp))
                            .unwrap_or_else(|| "<temp>".to_string());
                        cleanup_message =
                            format!("{message}; temp {temp_name} could not be destroyed: {error}");
                        warn!(
                            operation_id = %row.operation_id,
                            temp = %temp,
                            error = %error,
                            "volume migration rollback could not destroy the temp; reaper will retry"
                        );
                    }
                }
            }
        }
    }

    // Release the pre-commit reservation. The source is authoritative and
    // no guest is running; leaving the lease held would block the operator's
    // retry until TTL expiry. Read the current live lease rather than trusting
    // `row.lease_epoch`: accept-crash convergence may have created/renewed the
    // epoch after this row snapshot was taken. Only our own operation's lease
    // is released; a foreign holder stays untouched.
    let volume = parse_volume(&row.volume_id)?;
    let node = parse_node(&row.node_id)?;
    let lease_repo = VolumeLeaseRepository::new(pool.clone());
    let lease_epoch = match lease_repo.get(&volume).await {
        Ok(Some(lease))
            if lease.owner_node_id == node && lease.operation_id == row.operation_id =>
        {
            Some(lease.epoch)
        }
        Ok(_) => None,
        Err(error) => {
            warn!(
                operation_id = %row.operation_id,
                error = %error,
                "failed to read the volume lease while rolling back"
            );
            row.lease_epoch.and_then(|e| u64::try_from(e).ok())
        }
    };
    if let Some(epoch) = lease_epoch {
        if let Err(error) = lease_repo
            .release(
                &volume,
                &node,
                epoch,
                now_unix_ms(),
                "volume migration rolled back",
            )
            .await
        {
            warn!(
                operation_id = %row.operation_id,
                error = %error,
                "failed to release the volume migration lease after rollback"
            );
        }
    }

    let stored_message = owner_safe_text(row, &cleanup_message);
    fail_migration(
        pool,
        &row.operation_id,
        terminal_phase(outcome, &cleanup_code),
        &cleanup_code,
        &stored_message,
    )
    .await?;
    if temp_destroyed {
        let _ = sqlx::query(
            "UPDATE volume_migrations SET temp_destroyed_at = \
strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE operation_id = ?",
        )
        .bind(&row.operation_id)
        .execute(pool)
        .await;
    }
    Ok(())
}

/// A clean pre-commit rollback is journaled as `rolled_back`; everything
/// that could not finish (checksum quarantine, incomplete commit rollback,
/// reaper terminalisation) stays `failed`. The operation is necessarily
/// `Failed` in both cases because the intent did not succeed.
fn terminal_phase(outcome: TerminalOutcome, code: &str) -> &'static str {
    match outcome {
        TerminalOutcome::RolledBack if code != VOLUME_MIGRATION_ROLLBACK_INCOMPLETE => {
            PHASE_ROLLED_BACK
        }
        _ => PHASE_FAILED,
    }
}

async fn fail_migration(
    pool: &StorePool,
    operation_id: &str,
    phase: &str,
    code: &str,
    message: &str,
) -> Result<(), ChvError> {
    let phase = match phase {
        PHASE_ROLLED_BACK => PHASE_ROLLED_BACK,
        _ => PHASE_FAILED,
    };
    sqlx::query(
        "UPDATE volume_migrations SET phase = ?2, error_code = ?3, \
error_message = ?4, completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
WHERE operation_id = ?1 AND phase NOT IN ('completed','failed','rolled_back')",
    )
    .bind(operation_id)
    .bind(phase)
    .bind(code)
    .bind(message)
    .execute(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to terminalise volume migration: {e}"),
    })?;
    sqlx::query(
        "UPDATE operations SET status = 'Failed', error_code = ?2, error_message = ?3, \
updated_by = 'volume-migration', \
completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
WHERE operation_id = ?1 AND status IN ('Pending','Accepted','Running','RetryPending')",
    )
    .bind(operation_id)
    .bind(code)
    .bind(message)
    .execute(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to terminalise MigrateVolume operation: {e}"),
    })?;
    warn!(operation_id, code, message, "volume migration failed");
    Ok(())
}

/// Background task that fail-closes stalled E08 copies and reclaims orphan
/// temps after a grace window.
///
/// Deliberately separate from the VM-shaped [`crate::MigrationReaper`]: the
/// copy has no paused source to resume and no pending agent-cancel queue, and
/// its terminalisation is local to `volume_migrations`.
pub struct VolumeCopyReaper {
    pool: StorePool,
    node_client_pool: NodeClientPool,
    agent_transport: AgentTransportConfig,
    interval: std::time::Duration,
    stall_timeout_secs: i64,
    grace_secs: i64,
}

impl VolumeCopyReaper {
    pub fn new(
        pool: StorePool,
        node_client_pool: NodeClientPool,
        agent_transport: impl Into<AgentTransportConfig>,
    ) -> Self {
        Self {
            pool,
            node_client_pool,
            agent_transport: agent_transport.into(),
            interval: std::time::Duration::from_secs(60),
            stall_timeout_secs: 7200,
            grace_secs: 600,
        }
    }

    pub fn with_timeout_secs(mut self, stall_timeout_secs: i64) -> Self {
        self.stall_timeout_secs = stall_timeout_secs.max(1);
        self
    }

    pub fn with_grace_secs(mut self, grace_secs: i64) -> Self {
        self.grace_secs = grace_secs.max(0);
        self
    }

    pub async fn run(self, mut shutdown_rx: tokio::sync::watch::Receiver<()>) {
        info!(
            "volume copy reaper starting (interval={}s, stall_timeout={}s, grace={}s)",
            self.interval.as_secs(),
            self.stall_timeout_secs,
            self.grace_secs
        );
        let mut interval = tokio::time::interval(self.interval);
        loop {
            tokio::select! {
                _ = interval.tick() => {}
                _ = shutdown_rx.changed() => {
                    info!("volume copy reaper shutting down");
                    break;
                }
            }
            match sweep(
                &self.pool,
                &self.node_client_pool,
                &self.agent_transport,
                self.stall_timeout_secs,
                self.grace_secs,
            )
            .await
            {
                Ok(report) if report.stale_rows_terminalised > 0 || report.temps_destroyed > 0 => {
                    warn!(
                        stale_rows = report.stale_rows_terminalised,
                        temps_destroyed = report.temps_destroyed,
                        "volume copy reaper reclaimed E08 state"
                    );
                }
                Ok(_) => {}
                Err(error) => warn!(error = %error, "volume copy reaper tick failed"),
            }
        }
    }
}

/// Reaper sweep: terminalise stale non-terminal rows and destroy temps owned
/// by terminal or missing operations after a grace window.
pub async fn sweep(
    pool: &StorePool,
    node_client_pool: &NodeClientPool,
    agent_transport: &AgentTransportConfig,
    stall_timeout_secs: i64,
    grace_secs: i64,
) -> Result<ReapReport, ChvError> {
    let mut report = ReapReport::default();
    let stall_modifier = format!("-{} seconds", stall_timeout_secs.max(1));
    let stale: Vec<VolumeMigrationRow> = sqlx::query_as::<_, VolumeMigrationRow>(
        "SELECT m.* FROM volume_migrations m \
LEFT JOIN operations o ON o.operation_id = m.operation_id \
WHERE m.phase NOT IN ('completed','failed','rolled_back') \
AND (o.operation_id IS NULL OR m.updated_at < strftime('%Y-%m-%dT%H:%M:%SZ','now', ?1))",
    )
    .bind(&stall_modifier)
    .fetch_all(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read stale volume migrations: {e}"),
    })?;

    for row in stale {
        // Best-effort cancel before terminalising. A live un-cancelled copy
        // refuses destroy; the operation failure is still truthful.
        let mut client = connect_row(pool, node_client_pool, agent_transport, &row).await;
        if let Some(client) = client.as_mut() {
            if let Err(error) = client
                .cancel_volume_migration(&row.node_id, &row.volume_id, &row.operation_id)
                .await
            {
                warn!(
                    operation_id = %row.operation_id,
                    error = %error,
                    "reaper could not cancel a stale volume copy"
                );
            }
        }
        terminal_failure(
            pool,
            None,
            &row,
            VOLUME_MIGRATION_NOT_READY,
            "the control plane lost progress on this copy (restart or stall); the source remains authoritative",
            false,
            TerminalOutcome::Failed,
        )
        .await?;
        report.stale_rows_terminalised += 1;
    }

    let grace_modifier = format!("-{} seconds", grace_secs.max(0));
    let temps: Vec<VolumeMigrationRow> = sqlx::query_as::<_, VolumeMigrationRow>(
        "SELECT * FROM volume_migrations \
WHERE phase IN ('completed','failed','rolled_back') \
AND temp_locator IS NOT NULL AND temp_locator != '' \
AND temp_destroyed_at IS NULL \
AND updated_at < strftime('%Y-%m-%dT%H:%M:%SZ','now', ?1)",
    )
    .bind(&grace_modifier)
    .fetch_all(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read volume migration temps: {e}"),
    })?;

    for row in temps {
        let Some(temp) = row.temp_locator.as_deref() else {
            continue;
        };
        let Some(mut client) = connect_row(pool, node_client_pool, agent_transport, &row).await
        else {
            continue;
        };
        match client
            .destroy_volume_migration(
                &row.node_id,
                &row.volume_id,
                &row.operation_id,
                &row.nfs_mount_path,
                &row.nfs_fsid,
                temp,
            )
            .await
        {
            Ok(_) => {
                sqlx::query(
                    "UPDATE volume_migrations SET temp_destroyed_at = \
strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE operation_id = ?",
                )
                .bind(&row.operation_id)
                .execute(pool)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("failed to record temp cleanup: {e}"),
                })?;
                report.temps_destroyed += 1;
            }
            Err(error) => {
                warn!(
                    operation_id = %row.operation_id,
                    temp = %temp,
                    error = %error,
                    "reaper could not destroy a volume migration temp; will retry"
                );
            }
        }
    }

    Ok(report)
}

async fn connect_row(
    pool: &StorePool,
    node_client_pool: &NodeClientPool,
    agent_transport: &AgentTransportConfig,
    row: &VolumeMigrationRow,
) -> Option<crate::node_client::NodeClient> {
    let node_repo = NodeRepository::new(pool.clone());
    let resolved = match resolve_node_endpoint(&node_repo, agent_transport, &row.node_id).await {
        Ok(resolved) => resolved,
        Err(error) => {
            warn!(
                operation_id = %row.operation_id,
                error = %error,
                "could not resolve the copying node for volume migration"
            );
            return None;
        }
    };
    match node_client_pool
        .get_or_connect(&row.node_id, &resolved)
        .await
    {
        Ok(client) => Some(client),
        Err(error) => {
            warn!(
                operation_id = %row.operation_id,
                error = %error,
                "could not connect to the copying node for volume migration"
            );
            None
        }
    }
}

/// Capability probe used by tests: has the operation been terminalised?
pub async fn operation_status(
    pool: &StorePool,
    operation_id: &str,
) -> Result<Option<String>, ChvError> {
    sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
        .bind(operation_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to read operation {operation_id}: {e}"),
        })
}

/// Owner-facing locator fields are reduced to basenames so the HTTP status
/// surface never discloses absolute host export/mount paths.
fn owner_locator_basename(locator: Option<&str>) -> Option<String> {
    let locator = locator?.trim();
    if locator.is_empty() {
        return None;
    }
    Some(
        std::path::Path::new(locator)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| locator.to_string()),
    )
}

/// Reduce a terminal/status error message to the owner-safe form. Known host
/// paths from the journal are replaced with their basenames so an error that
/// embeds a temp/final/mount path cannot leak the exporting node's filesystem
/// layout through the status surface.
fn owner_safe_message(row: &VolumeMigrationRow) -> Option<String> {
    let raw = row.error_message.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    Some(owner_safe_text(row, raw))
}

/// Rewrite known absolute host export/mount paths in `raw` to basenames.
/// Includes the conventional final path even before `final_locator` is
/// journaled (e.g. a pre-swap commit recovery refusal) so stord errors cannot
/// leak the export mount layout through the journal or task surface.
fn owner_safe_text(row: &VolumeMigrationRow, raw: &str) -> String {
    let mut message = raw.to_string();
    let expected_final = || {
        let mount = row.nfs_mount_path.trim_end_matches('/');
        if mount.is_empty() {
            None
        } else {
            Some(format!("{mount}/{}.img", row.volume_id))
        }
    };
    let expected_final_owned = expected_final();
    for (path, display) in [
        (
            row.temp_locator.as_deref(),
            owner_locator_basename(row.temp_locator.as_deref()),
        ),
        (
            row.final_locator.as_deref(),
            owner_locator_basename(row.final_locator.as_deref()),
        ),
        (
            expected_final_owned.as_deref(),
            Some(format!("{}.img", row.volume_id)),
        ),
        (
            Some(row.nfs_mount_path.as_str()),
            owner_locator_basename(Some(row.nfs_mount_path.as_str())),
        ),
    ] {
        let Some(path) = path.filter(|path| !path.trim().is_empty()) else {
            continue;
        };
        let Some(display) = display else {
            continue;
        };
        if path != display {
            message = message.replace(path, &display);
        }
    }
    message
}

/// Convert the pending/terminal row into the BFF's status JSON shape. Kept
/// here so the read surface and the CLI cannot disagree about phase or
/// progress fields.
pub fn status_json(row: &VolumeMigrationRow) -> serde_json::Value {
    let percent = if row.total_bytes > 0 {
        (row.bytes_copied as f64 / row.total_bytes as f64 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let temp_locator = owner_locator_basename(row.temp_locator.as_deref());
    let final_locator = owner_locator_basename(row.final_locator.as_deref());
    serde_json::json!({
        "operation_id": row.operation_id,
        "volume_id": row.volume_id,
        "node_id": row.node_id,
        "source_class": row.source_class,
        "target_class": row.target_class,
        "phase": row.phase,
        "terminal": row.is_terminal(),
        "bytes_copied": row.bytes_copied,
        "total_bytes": row.total_bytes,
        "progress_percent": percent,
        "source_digest": row.source_digest,
        "dest_digest": row.dest_digest,
        "temp_locator": temp_locator,
        "final_locator": final_locator,
        "export_ref": row.export_ref,
        "error_code": row.error_code,
        "error_message": owner_safe_message(row),
        "expected_generation": row.expected_generation,
        "created_at": row.created_at,
        "updated_at": row.updated_at,
        "completed_at": row.completed_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_controlplane_store::{
        test_util::create_test_pool, NfsMountInput, NfsMountRepository, NfsMountStatus,
    };

    #[derive(Default)]
    struct MockAgentCalls {
        commits: std::sync::Mutex<Vec<(String, String, String)>>,
        closes: std::sync::atomic::AtomicUsize,
        cancels: std::sync::atomic::AtomicUsize,
        destroys: std::sync::atomic::AtomicUsize,
    }

    struct MockMigrationAgent {
        final_locator: String,
        commit_error: Option<String>,
        calls: std::sync::Arc<MockAgentCalls>,
    }

    fn mock_ack(operation_id: &str) -> proto::AckResponse {
        proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: operation_id.to_string(),
                status: chv_common::ACK_STATUS_OK.to_string(),
                node_observed_generation: "1".to_string(),
                error_code: String::new(),
                human_summary: "ok".to_string(),
                receiver_url: String::new(),
            }),
        }
    }

    macro_rules! mock_migration_agent_impl {
        ($($stub:ident($request:ty)),* $(,)?) => {
            #[tonic::async_trait]
            impl proto::lifecycle_service_server::LifecycleService for MockMigrationAgent {
                async fn snapshot_volume(
                    &self,
                    _request: tonic::Request<proto::SnapshotVolumeRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn restore_volume(
                    &self,
                    _request: tonic::Request<proto::RestoreVolumeRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn clone_volume(
                    &self,
                    _request: tonic::Request<proto::CloneVolumeRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn ping_vmm(
                    &self,
                    _request: tonic::Request<proto::PingVmmRequest>,
                ) -> Result<tonic::Response<proto::PingVmmResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn get_operation_status(
                    &self,
                    _request: tonic::Request<proto::GetOperationStatusRequest>,
                ) -> Result<tonic::Response<proto::GetOperationStatusResponse>, tonic::Status>
                {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn observe_vm_core_state(
                    &self,
                    _request: tonic::Request<proto::ObserveVmCoreStateRequest>,
                ) -> Result<tonic::Response<proto::ObserveVmCoreStateResponse>, tonic::Status>
                {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn probe_volume_artifact(
                    &self,
                    _request: tonic::Request<proto::ProbeVolumeArtifactRequest>,
                ) -> Result<tonic::Response<proto::ProbeVolumeArtifactResponse>, tonic::Status>
                {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn stat_volume_snapshot(
                    &self,
                    _request: tonic::Request<proto::StatVolumeSnapshotRequest>,
                ) -> Result<tonic::Response<proto::StatVolumeSnapshotResponse>, tonic::Status>
                {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn get_volume_migration_status(
                    &self,
                    _request: tonic::Request<proto::GetVolumeMigrationStatusRequest>,
                ) -> Result<
                    tonic::Response<proto::VolumeMigrationStatusResponse>,
                    tonic::Status,
                > {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn commit_volume_migration(
                    &self,
                    request: tonic::Request<proto::CommitVolumeMigrationRequest>,
                ) -> Result<
                    tonic::Response<proto::CommitVolumeMigrationResponse>,
                    tonic::Status,
                > {
                    let inner = request.into_inner();
                    self.calls.commits.lock().unwrap().push((
                        inner.volume_id.clone(),
                        inner.temp_locator.clone(),
                        inner.expected_digest.clone(),
                    ));
                    if let Some(code) = self.commit_error.as_deref() {
                        let mut status =
                            tonic::Status::failed_precondition(format!("{code}: refused"));
                        status.metadata_mut().insert(
                            chv_errors::REFUSAL_CODE_METADATA_KEY,
                            code.parse().expect("metadata code"),
                        );
                        return Err(status);
                    }
                    Ok(tonic::Response::new(proto::CommitVolumeMigrationResponse {
                        meta: Some(proto::ResultMeta {
                            operation_id: inner.operation_id,
                            status: chv_common::ACK_STATUS_OK.to_string(),
                            node_observed_generation: "1".to_string(),
                            error_code: String::new(),
                            human_summary: "committed".to_string(),
                            receiver_url: String::new(),
                        }),
                        volume_id: inner.volume_id,
                        final_locator: self.final_locator.clone(),
                    }))
                }

                async fn cancel_volume_migration(
                    &self,
                    request: tonic::Request<proto::CancelVolumeMigrationRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    self.calls
                        .cancels
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(tonic::Response::new(mock_ack(
                        &request.into_inner().operation_id,
                    )))
                }

                async fn close_volume_migration(
                    &self,
                    request: tonic::Request<proto::CloseVolumeMigrationRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    self.calls
                        .closes
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(tonic::Response::new(mock_ack(
                        &request.into_inner().operation_id,
                    )))
                }

                async fn destroy_volume_migration(
                    &self,
                    request: tonic::Request<proto::DestroyVolumeMigrationRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    self.calls
                        .destroys
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(tonic::Response::new(mock_ack(
                        &request.into_inner().operation_id,
                    )))
                }

                $(
                    async fn $stub(
                        &self,
                        _request: tonic::Request<$request>,
                    ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                        Err(tonic::Status::unimplemented("not exercised by this test"))
                    }
                )*
            }
        };
    }

    mock_migration_agent_impl!(
        create_vm(proto::CreateVmRequest),
        create_volume(proto::CreateVolumeRequest),
        delete_volume(proto::DeleteVolumeRequest),
        apply_network_policy(proto::ApplyNetworkPolicyRequest),
        start_vm(proto::StartVmRequest),
        stop_vm(proto::StopVmRequest),
        reboot_vm(proto::RebootVmRequest),
        delete_vm(proto::DeleteVmRequest),
        resize_vm(proto::ResizeVmRequest),
        pause_vm(proto::PauseVmRequest),
        resume_vm(proto::ResumeVmRequest),
        power_button_vm(proto::PowerButtonVmRequest),
        inject_nmi_vm(proto::InjectNmiVmRequest),
        attach_volume(proto::AttachVolumeRequest),
        detach_volume(proto::DetachVolumeRequest),
        resize_volume(proto::ResizeVolumeRequest),
        delete_volume_snapshot(proto::DeleteVolumeSnapshotRequest),
        add_disk(proto::AddDiskRequest),
        remove_device(proto::RemoveDeviceRequest),
        add_net(proto::AddNetRequest),
        attach_network(proto::AttachNetworkRequest),
        detach_network(proto::DetachNetworkRequest),
        replace_network_attachment(proto::ReplaceNetworkAttachmentRequest),
        attach_iso_media(proto::AttachIsoMediaRequest),
        detach_iso_media(proto::DetachIsoMediaRequest),
        update_boot_order(proto::UpdateBootOrderRequest),
        resize_disk(proto::ResizeDiskRequest),
        snapshot_vm(proto::SnapshotVmRequest),
        restore_snapshot(proto::RestoreSnapshotRequest),
        coredump_vm(proto::CoredumpVmRequest),
        pause_node_scheduling(proto::PauseNodeSchedulingRequest),
        resume_node_scheduling(proto::ResumeNodeSchedulingRequest),
        drain_node(proto::DrainNodeRequest),
        enter_maintenance(proto::EnterMaintenanceRequest),
        exit_maintenance(proto::ExitMaintenanceRequest),
        remove_node(proto::RemoveNodeRequest),
        start_network(proto::StartNetworkRequest),
        stop_network(proto::StopNetworkRequest),
        restart_network(proto::RestartNetworkRequest),
        migrate_vm(proto::MigrateVmRequest),
        update_overlay(proto::UpdateOverlayRequest),
        send_gratuitous_arp(proto::SendGratuitousArpRequest),
        resolve_inspect_required_operation(proto::ResolveInspectRequiredOperationRequest),
        migrate_volume(proto::MigrateVolumeRequest),
    );

    async fn spawn_migration_mock(
        final_locator: &str,
        commit_error: Option<&str>,
    ) -> (
        crate::node_client::NodeClient,
        std::sync::Arc<MockAgentCalls>,
        tempfile::TempDir,
    ) {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("agent.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind mock agent");
        let calls = std::sync::Arc::new(MockAgentCalls::default());
        let agent = MockMigrationAgent {
            final_locator: final_locator.to_string(),
            commit_error: commit_error.map(str::to_string),
            calls: calls.clone(),
        };
        tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(proto::lifecycle_service_server::LifecycleServiceServer::new(agent))
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(listener))
                .await;
        });
        let client = crate::node_client::NodeClient::connect(&socket)
            .await
            .expect("connect mock migration agent");
        (client, calls, dir)
    }

    async fn seed_node(pool: &StorePool, node_id: &str) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
            .bind(node_id)
            .bind(node_id)
            .bind(node_id)
            .execute(pool)
            .await
            .expect("seed node");
        sqlx::query(
            "INSERT INTO node_inventory (node_id, architecture, cpu_count, memory_bytes, storage_classes) \
VALUES (?, 'x86_64', 1, 1024, '[\"nfs\"]')",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .expect("seed node inventory");
    }

    #[allow(clippy::too_many_arguments)]
    async fn seed_facts_with(
        pool: &StorePool,
        node_id: &str,
        mount_path: &str,
        export_source: &str,
        fsid: &str,
        uid: Option<i64>,
        gid: Option<i64>,
        validated_unix_ms: i64,
        available: i64,
    ) {
        NfsMountRepository::new(pool.clone())
            .upsert(&NfsMountInput {
                node_id: NodeId::new(node_id).unwrap(),
                mount_path: mount_path.into(),
                export_source: export_source.into(),
                fsid: fsid.into(),
                fstype: "nfs4".into(),
                version: "4.1".into(),
                options: Some("rw,vers=4.1,hard".into()),
                writable: true,
                sparse_capable: true,
                uid,
                gid,
                capacity_bytes: available,
                available_bytes: available,
                validated_unix_ms,
                status: NfsMountStatus::Ok,
                detail: None,
            })
            .await
            .expect("seed nfs facts");
    }

    async fn seed_facts(pool: &StorePool, node_id: &str, available: i64) {
        seed_facts_with(
            pool,
            node_id,
            "/mnt/chv-shared",
            "10.0.0.5:/export/chv",
            "00000000000000ab",
            None,
            None,
            chv_common::now_unix_ms(),
            available,
        )
        .await;
    }

    async fn seed_export_row(
        pool: &StorePool,
        export_id: &str,
        server: &str,
        export_path: &str,
        enabled: bool,
    ) {
        sqlx::query(
            "INSERT INTO exports (export_id, server, export_path, enabled) VALUES (?, ?, ?, ?)",
        )
        .bind(export_id)
        .bind(server)
        .bind(export_path)
        .bind(i64::from(enabled))
        .execute(pool)
        .await
        .expect("seed export");
    }

    async fn seed_export(pool: &StorePool, export_id: &str) {
        seed_export_row(pool, export_id, "10.0.0.5", "/export/chv", true).await;
    }

    async fn seed_volume(
        pool: &StorePool,
        volume_id: &str,
        node_id: &str,
        class: &str,
        image_type: &str,
        attached: Option<&str>,
        capacity: i64,
    ) {
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
VALUES (?, ?, ?, ?, ?, ?, 0)",
        )
        .bind(volume_id)
        .bind(node_id)
        .bind(volume_id)
        .bind(capacity)
        .bind(class)
        .bind(image_type)
        .execute(pool)
        .await
        .expect("seed volume");
        sqlx::query(
            "INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status, attached_vm_id) \
VALUES (?, 7, 'Ready', ?)",
        )
        .bind(volume_id)
        .bind(attached)
        .execute(pool)
        .await
        .expect("seed volume desired state");
    }

    fn new_migration(volume_id: &str) -> NewVolumeMigration {
        NewVolumeMigration {
            volume_id: volume_id.to_string(),
            target_class: "nfs".to_string(),
            expected_generation: 7,
            requested_by: "tester".to_string(),
            export_ref: None,
        }
    }

    #[tokio::test]
    async fn accept_journals_one_operation_and_row_and_holds_the_lease() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(&pool, "vol-1", "node-a", "local", "raw", None, 1 << 20).await;

        let accepted = accept(&pool, new_migration("vol-1")).await.expect("accept");
        let row = load(&pool, &accepted.operation_id)
            .await
            .expect("load")
            .expect("row");
        assert_eq!(row.phase, PHASE_PENDING);
        assert_eq!(row.node_id, "node-a");
        assert_eq!(row.nfs_mount_path, "/mnt/chv-shared");
        assert!(row.lease_epoch.unwrap_or(0) > 0);
        assert_eq!(
            operation_status(&pool, &accepted.operation_id)
                .await
                .unwrap()
                .as_deref(),
            Some("Accepted")
        );

        // A replay with the same expected generation converges on the same
        // operation instead of creating a second row.
        let replay = accept(&pool, new_migration("vol-1")).await.expect("replay");
        assert_eq!(replay.operation_id, accepted.operation_id);

        // A different generation is a stale request.
        let mut changed = new_migration("vol-1");
        changed.expected_generation = 8;
        assert!(matches!(
            accept(&pool, changed).await,
            Err(ChvError::StaleGeneration { .. })
        ));
    }

    #[tokio::test]
    async fn accept_refuses_an_attached_source_with_the_contract_code() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-1', 'vm-1')")
            .execute(&pool)
            .await
            .unwrap();
        seed_volume(
            &pool,
            "vol-busy",
            "node-a",
            "local",
            "raw",
            Some("vm-1"),
            1 << 20,
        )
        .await;

        let error = accept(&pool, new_migration("vol-busy"))
            .await
            .expect_err("attached volume must be refused");
        assert!(matches!(
            error,
            ChvError::Precondition { ref code, .. } if code == VOLUME_MIGRATION_SOURCE_BUSY
        ));
        assert!(active_for_volume(&pool, "vol-busy")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn accept_refuses_non_raw_and_non_local_sources() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(&pool, "vol-qcow", "node-a", "local", "qcow2", None, 1 << 20).await;
        seed_volume(&pool, "vol-nfs", "node-a", "nfs", "raw", None, 1 << 20).await;

        for volume in ["vol-qcow", "vol-nfs"] {
            let error = accept(&pool, new_migration(volume))
                .await
                .expect_err("source must be local raw");
            assert!(
                matches!(error, ChvError::Unimplemented { .. }),
                "{volume}: {error:?}"
            );
        }
    }

    #[tokio::test]
    async fn accept_refuses_capacity_shortfall_on_the_fully_allocated_size() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        // Enough for the logical size but not for the headroom.
        seed_facts(&pool, "node-a", (1 << 20) + 1).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(&pool, "vol-tight", "node-a", "local", "raw", None, 1 << 20).await;

        let error = accept(&pool, new_migration("vol-tight"))
            .await
            .expect_err("headroom must be enforced");
        assert!(matches!(error, ChvError::ResourceExhausted { .. }));
    }

    #[tokio::test]
    async fn second_accept_while_active_is_in_progress() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(&pool, "vol-1", "node-a", "local", "raw", None, 1 << 20).await;

        let first = accept(&pool, new_migration("vol-1"))
            .await
            .expect("first accept");
        // Force a different idempotency key by changing the volume id would
        // create a different volume; instead verify the active index by
        // clearing the idempotency lookup path: a second row for the same
        // volume cannot exist even if the operation key differs.
        let inserted = sqlx::query(
            "INSERT INTO volume_migrations \
(operation_id, volume_id, node_id, source_class, target_class, \
expected_generation, capacity_bytes, phase, nfs_mount_path, nfs_fsid, \
export_ref, export_identity) \
VALUES ('other-op', 'vol-1', 'node-a', 'local', 'nfs', 7, 1048576, 'pending', \
'/mnt/chv-shared', '00000000000000ab', \
'exp-shared', '10.0.0.5:/export/chv')",
        )
        .execute(&pool)
        .await;
        assert!(
            inserted.is_err(),
            "partial unique index must refuse a second active row"
        );
        assert_eq!(
            active_for_volume(&pool, "vol-1")
                .await
                .unwrap()
                .unwrap()
                .operation_id,
            first.operation_id
        );
    }

    #[tokio::test]
    async fn attach_and_start_guards_see_the_active_row() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(&pool, "vol-1", "node-a", "local", "raw", None, 1 << 20).await;
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-1', 'vm-1')")
            .execute(&pool)
            .await
            .unwrap();
        accept(&pool, new_migration("vol-1")).await.expect("accept");

        let error = ensure_no_active(&pool, "vol-1")
            .await
            .expect_err("attach guard");
        assert!(matches!(
            error,
            ChvError::Precondition { ref code, .. } if code == VOLUME_MIGRATION_IN_PROGRESS
        ));
        assert!(ensure_vm_volumes_not_migrating(&pool, "vm-1").await.is_ok());
        sqlx::query(
            "UPDATE volume_desired_state SET attached_vm_id = 'vm-1' WHERE volume_id = 'vol-1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(ensure_vm_volumes_not_migrating(&pool, "vm-1")
            .await
            .is_err());
    }

    #[tokio::test]
    async fn status_json_reports_real_progress_and_terminal_state() {
        let row = VolumeMigrationRow {
            operation_id: "MigrateVolume-x".into(),
            volume_id: "vol-1".into(),
            node_id: "node-a".into(),
            source_class: "local".into(),
            target_class: "nfs".into(),
            expected_generation: 7,
            capacity_bytes: 100,
            phase: PHASE_COPYING.into(),
            bytes_copied: 25,
            total_bytes: 100,
            source_digest: None,
            dest_digest: None,
            temp_locator: Some("/mnt/chv-shared/vol-1.migr-deadbeef.img".into()),
            final_locator: None,
            nfs_mount_path: "/mnt/chv-shared".into(),
            nfs_fsid: "00000000000000ab".into(),
            export_ref: "exp-shared".into(),
            export_identity: "10.0.0.5:/export/chv".into(),
            lease_epoch: Some(2),
            error_code: None,
            error_message: None,
            requested_by: Some("tester".into()),
            created_at: "2026-12-11T00:00:00Z".into(),
            updated_at: "2026-12-11T00:00:01Z".into(),
            completed_at: None,
            temp_destroyed_at: None,
        };
        let json = status_json(&row);
        assert_eq!(json["progress_percent"], 25.0);
        assert_eq!(json["terminal"], false);
        assert_eq!(
            json["temp_locator"], "vol-1.migr-deadbeef.img",
            "owner-facing status must not disclose the absolute host export path"
        );
        assert_eq!(json["export_ref"], "exp-shared");
    }

    async fn volume_state(pool: &StorePool, volume_id: &str) -> (String, String, i64, i64) {
        sqlx::query_as(
            "SELECT COALESCE(v.storage_class,''), v.image_type, v.migratable, \
vds.desired_generation \
FROM volumes v JOIN volume_desired_state vds ON vds.volume_id = v.volume_id \
WHERE v.volume_id = ?",
        )
        .bind(volume_id)
        .fetch_one(pool)
        .await
        .expect("volume state")
    }

    #[tokio::test]
    async fn commit_swap_switches_class_and_bumps_the_generation_exactly_once() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(&pool, "vol-1", "node-a", "local", "raw", None, 1 << 20).await;
        let accepted = accept(&pool, new_migration("vol-1")).await.expect("accept");
        let mut row = load(&pool, &accepted.operation_id)
            .await
            .expect("load")
            .expect("row");
        row.source_digest = Some("sha256:aa".into());
        row.dest_digest = Some("sha256:aa".into());
        row.temp_locator = Some("/mnt/chv-shared/vol-1.migr-deadbeef.img".into());

        swap_volume_locator(&pool, &row, "/mnt/chv-shared/vol-1.img")
            .await
            .expect("first swap");
        assert_eq!(
            volume_state(&pool, "vol-1").await,
            ("nfs".into(), "raw".into(), 1, 8)
        );
        let after = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        assert_eq!(after.phase, PHASE_COMMITTING);
        assert_eq!(
            after.final_locator.as_deref(),
            Some("/mnt/chv-shared/vol-1.img")
        );

        // A crash replay after the swap must converge, not bump again.
        swap_volume_locator(&pool, &row, "/mnt/chv-shared/vol-1.img")
            .await
            .expect("replayed swap");
        assert_eq!(
            volume_state(&pool, "vol-1").await,
            ("nfs".into(), "raw".into(), 1, 8)
        );
    }

    #[tokio::test]
    async fn commit_swap_refuses_a_volume_that_is_neither_local_nor_nfs() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        // A third party changed the class between accept and commit.
        seed_volume(&pool, "vol-1", "node-a", "ceph", "raw", None, 1 << 20).await;
        sqlx::query(
            "INSERT INTO volume_migrations \
(operation_id, volume_id, node_id, source_class, target_class, \
expected_generation, capacity_bytes, phase, nfs_mount_path, nfs_fsid, \
export_ref, export_identity) \
VALUES ('op-1', 'vol-1', 'node-a', 'local', 'nfs', 7, 1048576, 'committing', \
'/mnt/chv-shared', '00000000000000ab', \
'exp-shared', '10.0.0.5:/export/chv')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let row = load(&pool, "op-1").await.unwrap().unwrap();

        let error = swap_volume_locator(&pool, &row, "/mnt/chv-shared/vol-1.img")
            .await
            .expect_err("a ceph volume cannot be claimed as a completed local→nfs copy");
        assert!(matches!(
            error,
            ChvError::Precondition { ref code, .. } if code == VOLUME_MIGRATION_ROLLBACK_INCOMPLETE
        ));
        // The refused swap left the third party's class intact.
        assert_eq!(
            volume_state(&pool, "vol-1").await,
            ("ceph".into(), "raw".into(), 0, 7)
        );
    }

    #[tokio::test]
    async fn commit_swap_replay_requires_a_recorded_final_locator() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(&pool, "vol-1", "node-a", "local", "raw", None, 1 << 20).await;
        let accepted = accept(&pool, new_migration("vol-1")).await.expect("accept");
        let row = load(&pool, &accepted.operation_id)
            .await
            .expect("load")
            .expect("row");
        // Simulate a partial/pre-fix row where the volume already looks
        // committed but the journal never recorded the final locator. A
        // replay must not accept the swap on the volume state alone.
        sqlx::query(
            "UPDATE volumes SET storage_class = 'nfs', image_type = 'raw', migratable = 1, \
export_ref = 'exp-shared' WHERE volume_id = 'vol-1'",
        )
        .execute(&pool)
        .await
        .unwrap();

        let error = swap_volume_locator(&pool, &row, "/mnt/chv-shared/vol-1.img")
            .await
            .expect_err("a replay without a journaled final locator must fail closed");
        assert!(matches!(
            error,
            ChvError::Precondition { ref code, .. } if code == VOLUME_MIGRATION_ROLLBACK_INCOMPLETE
        ));
    }

    #[test]
    fn terminal_phase_distinguishes_clean_rollback_from_incomplete_or_failed() {
        // §5.7 step 7: a clean pre-commit rollback is `rolled_back`, while a
        // rollback that could not finish is `failed`/`ROLLBACK_INCOMPLETE`.
        assert_eq!(
            terminal_phase(TerminalOutcome::RolledBack, VOLUME_MIGRATION_NOT_READY),
            PHASE_ROLLED_BACK
        );
        assert_eq!(
            terminal_phase(
                TerminalOutcome::RolledBack,
                VOLUME_MIGRATION_ROLLBACK_INCOMPLETE
            ),
            PHASE_FAILED
        );
        assert_eq!(
            terminal_phase(TerminalOutcome::Failed, VOLUME_MIGRATION_NOT_READY),
            PHASE_FAILED
        );
    }

    #[tokio::test]
    async fn sweep_fail_closes_a_stalled_row_releases_the_lease_and_fails_the_operation() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(&pool, "vol-1", "node-a", "local", "raw", None, 1 << 20).await;
        let accepted = accept(&pool, new_migration("vol-1")).await.expect("accept");

        // Pretend the row has not been touched for longer than the stall
        // timeout. The reaper's predicate is `updated_at < now - timeout`.
        sqlx::query(
            "UPDATE volume_migrations SET updated_at = \
strftime('%Y-%m-%dT%H:%M:%SZ','now','-10000 seconds') \
WHERE operation_id = ?",
        )
        .bind(&accepted.operation_id)
        .execute(&pool)
        .await
        .unwrap();

        let report = sweep(
            &pool,
            &NodeClientPool::new(),
            &AgentTransportConfig::default(),
            7200,
            600,
        )
        .await
        .expect("sweep");
        assert_eq!(report.stale_rows_terminalised, 1);

        let row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        assert_eq!(row.phase, PHASE_FAILED);
        assert_eq!(row.error_code.as_deref(), Some(VOLUME_MIGRATION_NOT_READY));
        assert_eq!(
            operation_status(&pool, &accepted.operation_id)
                .await
                .unwrap()
                .as_deref(),
            Some("Failed")
        );
        // The source is authoritative and the pre-commit lease must not
        // linger for its TTL after the reaper fails the copy.
        let lease = VolumeLeaseRepository::new(pool.clone())
            .get(&ResourceId::new("vol-1").unwrap())
            .await
            .expect("read lease");
        assert!(
            lease.is_none(),
            "the failed copy must not keep a live lease: {lease:?}"
        );
    }

    #[tokio::test]
    async fn committed_volume_carries_portable_export_ref_and_resolves_on_another_node() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(
            &pool,
            "vol-portable",
            "node-a",
            "local",
            "raw",
            None,
            1 << 20,
        )
        .await;

        // Omitting export_ref derives the canonical portable identity from the
        // fresh mount facts and the registry, and journals that identity.
        let accepted = accept(&pool, new_migration("vol-portable"))
            .await
            .expect("accept derived export_ref");
        let mut row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        assert_eq!(row.export_ref, "exp-shared");
        assert_eq!(row.export_identity, "10.0.0.5:/export/chv");

        row.source_digest = Some("sha256:aa".into());
        row.dest_digest = Some("sha256:aa".into());
        row.temp_locator = Some("/mnt/chv-shared/vol-portable.migr-deadbeef.img".into());
        swap_volume_locator(&pool, &row, "/mnt/chv-shared/vol-portable.img")
            .await
            .expect("swap");
        let volume_export_ref: Option<String> =
            sqlx::query_scalar("SELECT export_ref FROM volumes WHERE volume_id = 'vol-portable'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            volume_export_ref.as_deref(),
            Some("exp-shared"),
            "the committed volume must carry its portable export_ref"
        );

        // A different node mounts the same canonical export at a different
        // absolute path and with a different observed fsid; placement still
        // resolves by export identity (no fsid/dataset lineage is invented).
        seed_node(&pool, "node-b").await;
        seed_facts_with(
            &pool,
            "node-b",
            "/mnt/node-b/shared",
            "10.0.0.5:/export/chv",
            "00000000000000cd",
            None,
            None,
            chv_common::now_unix_ms(),
            1 << 40,
        )
        .await;
        let resolved = StorageExportRepository::new(pool.clone())
            .resolve_for_node_in_mode(
                "exp-shared",
                &NodeId::new("node-b").unwrap(),
                "cross-node start",
                ExportResolveMode::Placement,
            )
            .await
            .expect("committed volume must resolve on another node");
        assert_eq!(resolved.mount.mount_path, "/mnt/node-b/shared");
        assert_eq!(
            resolved.export.identity().unwrap().to_string(),
            "10.0.0.5:/export/chv"
        );
    }

    #[tokio::test]
    async fn accept_fails_closed_for_unknown_disabled_ambiguous_and_mismatched_exports() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_volume(
            &pool,
            "vol-fail-closed",
            "node-a",
            "local",
            "raw",
            None,
            1 << 20,
        )
        .await;

        let unknown = || {
            let mut input = new_migration("vol-fail-closed");
            input.export_ref = Some("exp-missing".into());
            input
        };
        assert!(matches!(
            accept(&pool, unknown()).await,
            Err(ChvError::Precondition { ref code, .. }) if code == "NFS_EXPORT_UNKNOWN"
        ));

        seed_export_row(&pool, "exp-disabled", "10.0.0.5", "/export/chv", false).await;
        let mut disabled = new_migration("vol-fail-closed");
        disabled.export_ref = Some("exp-disabled".into());
        assert!(matches!(
            accept(&pool, disabled).await,
            Err(ChvError::Precondition { ref code, .. }) if code == "NFS_EXPORT_DISABLED"
        ));
        sqlx::query("DELETE FROM exports WHERE export_id = 'exp-disabled'")
            .execute(&pool)
            .await
            .unwrap();

        // Omitting export_ref must not fall back to the legacy same-path gate
        // when no registry row matches the mounted canonical identity.
        assert!(matches!(
            accept(&pool, new_migration("vol-fail-closed")).await,
            Err(ChvError::Precondition { ref code, .. }) if code == "NFS_EXPORT_UNKNOWN"
        ));

        seed_export(&pool, "exp-shared").await;
        seed_export_row(&pool, "exp-other", "10.0.0.6", "/export/other", true).await;
        let mut mismatched = new_migration("vol-fail-closed");
        mismatched.export_ref = Some("exp-other".into());
        match accept(&pool, mismatched).await {
            Err(ChvError::BackendUnavailable { ref reason, .. }) => {
                assert!(reason.contains("NFS_EXPORT_UNMOUNTED"), "{reason}");
            }
            other => panic!("expected unavailable mismatched export, got {other:?}"),
        }

        // Two registry rows canonicalizing to the same identity are ambiguous.
        seed_export_row(&pool, "exp-twin", "10.0.0.5", "/export/chv/", true).await;
        assert!(matches!(
            accept(&pool, new_migration("vol-fail-closed")).await,
            Err(ChvError::Precondition { ref code, .. })
                if code == "NFS_EXPORT_IDENTITY_MISMATCH"
        ));
        sqlx::query("DELETE FROM exports WHERE export_id = 'exp-twin'")
            .execute(&pool)
            .await
            .unwrap();

        // Stale facts stay retryable/unavailable rather than being accepted.
        sqlx::query("UPDATE node_nfs_mounts SET validated_unix_ms = 1 WHERE node_id = 'node-a'")
            .execute(&pool)
            .await
            .unwrap();
        match accept(&pool, new_migration("vol-fail-closed")).await {
            Err(ChvError::BackendUnavailable { ref reason, .. }) => {
                assert!(reason.contains("NFS_FACTS_STALE"), "{reason}");
            }
            other => panic!("expected stale-facts refusal, got {other:?}"),
        }

        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM volume_migrations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0, "every failed-closed accept must journal nothing");
    }

    #[tokio::test]
    async fn start_terminalises_disabled_export_and_changed_mount_identity() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(
            &pool,
            "vol-disabled",
            "node-a",
            "local",
            "raw",
            None,
            1 << 20,
        )
        .await;
        let accepted = accept(&pool, new_migration("vol-disabled"))
            .await
            .expect("accept");
        sqlx::query("UPDATE exports SET enabled = 0 WHERE export_id = 'exp-shared'")
            .execute(&pool)
            .await
            .unwrap();
        start(
            &pool,
            &NodeClientPool::new(),
            &AgentTransportConfig::default(),
            &accepted.operation_id,
        )
        .await
        .expect("terminal refusal is recorded");
        let row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        assert_eq!(row.phase, PHASE_ROLLED_BACK);
        assert_eq!(row.error_code.as_deref(), Some("NFS_EXPORT_DISABLED"));
        let lease = VolumeLeaseRepository::new(pool.clone())
            .get(&ResourceId::new("vol-disabled").unwrap())
            .await
            .unwrap();
        assert!(lease.is_none(), "terminal refusal must release our lease");

        // A fresh row whose mount observation moved to a different path after
        // accept must not silently copy through the new path.
        sqlx::query("UPDATE exports SET enabled = 1 WHERE export_id = 'exp-shared'")
            .execute(&pool)
            .await
            .unwrap();
        seed_volume(&pool, "vol-moved", "node-a", "local", "raw", None, 1 << 20).await;
        let accepted = accept(&pool, new_migration("vol-moved"))
            .await
            .expect("accept second");
        seed_facts_with(
            &pool,
            "node-a",
            "/mnt/moved-shared",
            "10.0.0.5:/export/chv",
            "00000000000000ab",
            None,
            None,
            chv_common::now_unix_ms(),
            1 << 40,
        )
        .await;
        start(
            &pool,
            &NodeClientPool::new(),
            &AgentTransportConfig::default(),
            &accepted.operation_id,
        )
        .await
        .expect("identity refusal is recorded");
        let row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        assert_eq!(row.phase, PHASE_ROLLED_BACK);
        assert_eq!(
            row.error_code.as_deref(),
            Some(NFS_EXPORT_IDENTITY_MISMATCH)
        );
        let message = row.error_message.as_deref().unwrap_or("");
        assert!(
            !message.contains("/mnt/"),
            "stored refusal must not expose host mount paths: {message}"
        );
    }

    #[tokio::test]
    async fn start_keeps_stale_facts_retryable_instead_of_terminalising() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(&pool, "vol-stale", "node-a", "local", "raw", None, 1 << 20).await;
        let accepted = accept(&pool, new_migration("vol-stale"))
            .await
            .expect("accept");
        sqlx::query("UPDATE node_nfs_mounts SET validated_unix_ms = 1 WHERE node_id = 'node-a'")
            .execute(&pool)
            .await
            .unwrap();

        let error = start(
            &pool,
            &NodeClientPool::new(),
            &AgentTransportConfig::default(),
            &accepted.operation_id,
        )
        .await
        .expect_err("stale facts must remain retryable");
        assert!(matches!(
            error,
            ChvError::BackendUnavailable { ref reason, .. } if reason.contains("NFS_FACTS_STALE")
        ));
        let row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        assert_eq!(row.phase, PHASE_PENDING);
        assert!(row.error_code.is_none());
    }

    #[tokio::test]
    async fn accept_crash_before_lease_converges_deterministically_in_start_and_advance() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(&pool, "vol-crash", "node-a", "local", "raw", None, 1 << 20).await;
        let accepted = accept(&pool, new_migration("vol-crash"))
            .await
            .expect("accept");
        let volume = ResourceId::new("vol-crash").unwrap();
        let repo = VolumeLeaseRepository::new(pool.clone());

        // Simulate an accept crash between journal commit and lease acquire.
        sqlx::query("DELETE FROM volume_lease WHERE volume_id = 'vol-crash'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE volume_migrations SET lease_epoch = NULL WHERE operation_id = ?")
            .bind(&accepted.operation_id)
            .execute(&pool)
            .await
            .unwrap();

        // `start` is the dispatch path. No agent endpoint is configured, so
        // dispatch fails afterwards, but lease convergence must happen first
        // and deterministically.
        let _ = start(
            &pool,
            &NodeClientPool::new(),
            &AgentTransportConfig::default(),
            &accepted.operation_id,
        )
        .await;
        let lease = repo
            .get(&volume)
            .await
            .unwrap()
            .expect("start must converge the destination lease");
        assert_eq!(lease.owner_node_id.as_str(), "node-a");
        assert_eq!(lease.operation_id, accepted.operation_id);
        let row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        assert_eq!(row.phase, PHASE_PENDING);
        assert_eq!(row.lease_epoch, Some(lease.epoch as i64));

        // Repeated convergence renews the same single live row/epoch instead
        // of creating a second authority or second live copy.
        let again = converge_migration_lease(&pool, &row).await.unwrap();
        assert_eq!(again.lease_epoch, lease.epoch);
        let live_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_lease WHERE volume_id = 'vol-crash' AND released_unix_ms IS NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(live_count, 1);

        // The same crash window observed by `advance` on a copying row.
        sqlx::query("DELETE FROM volume_lease WHERE volume_id = 'vol-crash'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE volume_migrations SET lease_epoch = NULL, phase = 'copying' WHERE operation_id = ?",
        )
        .bind(&accepted.operation_id)
        .execute(&pool)
        .await
        .unwrap();
        let _ = advance(
            &pool,
            &NodeClientPool::new(),
            &AgentTransportConfig::default(),
            &accepted.operation_id,
        )
        .await;
        let lease = repo
            .get(&volume)
            .await
            .unwrap()
            .expect("advance must converge the destination lease");
        assert_eq!(lease.owner_node_id.as_str(), "node-a");
        assert_eq!(lease.operation_id, accepted.operation_id);
        let row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        assert_eq!(row.phase, PHASE_COPYING);
        assert_eq!(row.lease_epoch, Some(lease.epoch as i64));
        let live_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_lease WHERE volume_id = 'vol-crash' AND released_unix_ms IS NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(live_count, 1);
    }

    #[tokio::test]
    async fn advance_refuses_a_foreign_live_lease_and_leaves_it_untouched() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_node(&pool, "node-b").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(
            &pool,
            "vol-foreign",
            "node-a",
            "local",
            "raw",
            None,
            1 << 20,
        )
        .await;
        let accepted = accept(&pool, new_migration("vol-foreign"))
            .await
            .expect("accept");
        let volume = ResourceId::new("vol-foreign").unwrap();
        let repo = VolumeLeaseRepository::new(pool.clone());
        let row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        repo.release(
            &volume,
            &NodeId::new("node-a").unwrap(),
            row.lease_epoch.unwrap() as u64,
            chv_common::now_unix_ms(),
            "test handoff to foreign holder",
        )
        .await
        .unwrap();
        let foreign = repo
            .acquire(
                &volume,
                &NodeId::new("node-b").unwrap(),
                "other-operation",
                LeasePurpose::Write,
                chv_common::now_unix_ms(),
            )
            .await
            .unwrap();
        sqlx::query(
            "UPDATE volume_migrations SET phase = 'copying', lease_epoch = NULL WHERE operation_id = ?",
        )
        .bind(&accepted.operation_id)
        .execute(&pool)
        .await
        .unwrap();

        advance(
            &pool,
            &NodeClientPool::new(),
            &AgentTransportConfig::default(),
            &accepted.operation_id,
        )
        .await
        .expect("lease refusal is terminal for our migration");
        let row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        assert_eq!(row.phase, PHASE_ROLLED_BACK);
        assert_eq!(row.error_code.as_deref(), Some("NFS_LEASE_HELD"));
        let still_foreign = repo
            .get(&volume)
            .await
            .unwrap()
            .expect("a foreign lease must never be released by our rollback");
        assert_eq!(still_foreign.owner_node_id.as_str(), "node-b");
        assert_eq!(still_foreign.operation_id, "other-operation");
        assert_eq!(still_foreign.epoch, foreign.epoch);
    }

    #[tokio::test]
    async fn advance_refuses_a_fenced_lease_without_clearing_the_fence() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(&pool, "vol-fenced", "node-a", "local", "raw", None, 1 << 20).await;
        let accepted = accept(&pool, new_migration("vol-fenced"))
            .await
            .expect("accept");
        let volume = ResourceId::new("vol-fenced").unwrap();
        sqlx::query(
            "UPDATE volume_lease SET state = 'fenced' WHERE volume_id = 'vol-fenced' AND released_unix_ms IS NULL",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE volume_migrations SET phase = 'copying', lease_epoch = NULL WHERE operation_id = ?",
        )
        .bind(&accepted.operation_id)
        .execute(&pool)
        .await
        .unwrap();

        advance(
            &pool,
            &NodeClientPool::new(),
            &AgentTransportConfig::default(),
            &accepted.operation_id,
        )
        .await
        .expect("fenced refusal is terminal");
        let row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        assert_eq!(row.phase, PHASE_ROLLED_BACK);
        assert_eq!(row.error_code.as_deref(), Some("NFS_LEASE_FENCED"));
        let lease = VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .unwrap()
            .expect("fence remains for operator reconciliation");
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Fenced);
    }

    #[tokio::test]
    async fn commit_retry_converges_the_lease_and_refuses_a_fenced_epoch() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(
            &pool,
            "vol-commit-lease",
            "node-a",
            "local",
            "raw",
            None,
            1 << 20,
        )
        .await;
        let accepted = accept(&pool, new_migration("vol-commit-lease"))
            .await
            .expect("accept");
        let volume = ResourceId::new("vol-commit-lease").unwrap();
        let repo = VolumeLeaseRepository::new(pool.clone());

        // Simulate a committing retry whose lease row was lost before the
        // commit tick. Convergence must recreate and persist the epoch before
        // any commit dispatch.
        sqlx::query("DELETE FROM volume_lease WHERE volume_id = 'vol-commit-lease'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE volume_migrations SET phase = 'committing', lease_epoch = NULL, \
source_digest = 'sha256:aa', dest_digest = 'sha256:aa', \
temp_locator = '/mnt/chv-shared/vol-commit-lease.migr-deadbeef.img' \
WHERE operation_id = ?",
        )
        .bind(&accepted.operation_id)
        .execute(&pool)
        .await
        .unwrap();
        // No agent endpoint is configured, so dispatch fails afterwards, but
        // lease convergence must happen first and keep the row retryable.
        let _ = advance(
            &pool,
            &NodeClientPool::new(),
            &AgentTransportConfig::default(),
            &accepted.operation_id,
        )
        .await;
        let lease = repo
            .get(&volume)
            .await
            .unwrap()
            .expect("advance must converge the lease on a committing row");
        assert_eq!(lease.owner_node_id.as_str(), "node-a");
        assert_eq!(lease.operation_id, accepted.operation_id);
        let row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        assert_eq!(row.phase, PHASE_COMMITTING);
        assert_eq!(row.lease_epoch, Some(lease.epoch as i64));

        // A fenced lease must stop the commit retry and fail closed without
        // clearing the operator fence or destroying artifacts.
        sqlx::query(
            "UPDATE volume_lease SET state = 'fenced' WHERE volume_id = 'vol-commit-lease' \
AND released_unix_ms IS NULL",
        )
        .execute(&pool)
        .await
        .unwrap();
        advance(
            &pool,
            &NodeClientPool::new(),
            &AgentTransportConfig::default(),
            &accepted.operation_id,
        )
        .await
        .expect("fenced committing lease is terminal");
        let row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        assert_eq!(row.phase, PHASE_FAILED);
        assert_eq!(row.error_code.as_deref(), Some("NFS_LEASE_FENCED"));
        let fenced = VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .unwrap()
            .expect("fence remains for operator reconciliation");
        assert_eq!(fenced.state, chv_controlplane_store::LeaseState::Fenced);
    }

    #[tokio::test]
    async fn finish_commit_destination_exists_refusal_is_terminal() {
        let pool = create_test_pool().await;
        let temp = "/mnt/chv-shared/vol-exists.migr-deadbeef.img";
        let final_path = "/mnt/chv-shared/vol-exists.img";
        let row = prepare_committing_row(&pool, "vol-exists", "local", temp).await;
        let (mut client, calls, _dir) =
            spawn_migration_mock(final_path, Some("VOLUME_MIGRATION_DESTINATION_EXISTS")).await;

        finish_commit(&pool, &mut client, &row)
            .await
            .expect("a coded destination collision is terminal, not retried forever");
        let stored = load(&pool, &row.operation_id).await.unwrap().unwrap();
        assert_eq!(stored.phase, PHASE_FAILED);
        assert_eq!(
            stored.error_code.as_deref(),
            Some("VOLUME_MIGRATION_DESTINATION_EXISTS")
        );
        assert_eq!(
            operation_status(&pool, &row.operation_id)
                .await
                .unwrap()
                .as_deref(),
            Some("Failed")
        );
        assert_eq!(calls.commits.lock().unwrap().len(), 1);
        assert_eq!(
            calls.closes.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a refused commit must not report its fence closed"
        );
    }

    #[tokio::test]
    async fn status_and_terminal_failure_redact_absolute_host_export_paths() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(&pool, "vol-redact", "node-a", "local", "raw", None, 1 << 20).await;
        let accepted = accept(&pool, new_migration("vol-redact"))
            .await
            .expect("accept");
        let mut row = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        row.temp_locator = Some("/mnt/chv-shared/vol-redact.migr-deadbeef.img".into());
        row.final_locator = Some("/mnt/chv-shared/vol-redact.img".into());
        row.error_message = Some(
            "failed at /mnt/chv-shared/vol-redact.migr-deadbeef.img -> \
             /mnt/chv-shared/vol-redact.img on /mnt/chv-shared"
                .into(),
        );
        let json = status_json(&row);
        let message = json["error_message"].as_str().unwrap();
        assert!(!message.contains("/mnt/"), "{message}");
        assert!(
            message.contains("vol-redact.migr-deadbeef.img"),
            "{message}"
        );
        assert!(message.contains("vol-redact.img"), "{message}");

        // The expected final path is redacted even before `final_locator` is
        // journaled (pre-swap commit recovery errors).
        let mut pre_swap = row.clone();
        pre_swap.final_locator = None;
        pre_swap.error_message = Some("cannot commit /mnt/chv-shared/vol-redact.img".into());
        assert_eq!(
            status_json(&pre_swap)["error_message"],
            "cannot commit vol-redact.img"
        );

        // Persisted terminal error messages (migration + operation task
        // surfaces) are stored redacted, not just formatted at read time.
        let raw = format!(
            "failed on {} under {}",
            row.temp_locator.as_deref().unwrap(),
            row.nfs_mount_path
        );
        terminal_failure(
            &pool,
            None,
            &row,
            VOLUME_MIGRATION_NOT_READY,
            &raw,
            false,
            TerminalOutcome::Failed,
        )
        .await
        .unwrap();
        let stored = load(&pool, &accepted.operation_id).await.unwrap().unwrap();
        let stored_message = stored.error_message.as_deref().unwrap();
        assert!(!stored_message.contains("/mnt/"), "{stored_message}");
        let operation_message: Option<String> =
            sqlx::query_scalar("SELECT error_message FROM operations WHERE operation_id = ?")
                .bind(&accepted.operation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let operation_message = operation_message.unwrap();
        assert!(!operation_message.contains("/mnt/"), "{operation_message}");
    }

    #[test]
    fn typed_export_resolve_errors_map_without_string_splitting() {
        use chv_controlplane_store::{ExportResolveError, ExportUnavailableCode};

        let unknown = map_export_resolve_error_for_migration(
            ExportResolveError::UnknownExport("exp".into()),
            "node-a",
            "test",
        );
        assert!(matches!(
            unknown,
            ChvError::Precondition { ref code, .. } if code == "NFS_EXPORT_UNKNOWN"
        ));
        let disabled = map_export_resolve_error_for_migration(
            ExportResolveError::DisabledExport("exp".into()),
            "node-a",
            "test",
        );
        assert!(matches!(
            disabled,
            ChvError::Precondition { ref code, .. } if code == "NFS_EXPORT_DISABLED"
        ));
        let ambiguous = map_export_resolve_error_for_migration(
            ExportResolveError::AmbiguousIdentity {
                export_ref: "exp".into(),
                identity: "10.0.0.5:/export/chv".into(),
            },
            "node-a",
            "test",
        );
        assert!(matches!(
            ambiguous,
            ChvError::Precondition { ref code, .. }
                if code == "NFS_EXPORT_IDENTITY_MISMATCH"
        ));
        let uid = map_export_resolve_error_for_migration(
            ExportResolveError::Unavailable {
                code: ExportUnavailableCode::NfsUidMismatch,
                message: "NFS_UID_MISMATCH: a:b".into(),
            },
            "node-a",
            "test",
        );
        assert!(matches!(uid, ChvError::AccessDenied { .. }));
        let stale = map_export_resolve_error_for_migration(
            ExportResolveError::Unavailable {
                code: ExportUnavailableCode::NfsFactsStale,
                message: "NFS_FACTS_STALE: stale".into(),
            },
            "node-a",
            "test",
        );
        assert!(matches!(
            stale,
            ChvError::BackendUnavailable { ref reason, .. } if reason.contains("NFS_FACTS_STALE")
        ));
        assert_eq!(
            ExportUnavailableCode::NfsExportUnmounted.as_str(),
            "NFS_EXPORT_UNMOUNTED"
        );
    }

    #[tokio::test]
    async fn accept_time_start_vm_guard_refuses_before_journaling_an_operation() {
        use crate::lifecycle::{LifecycleService, LifecycleServiceImplementation};
        use chv_controlplane_store::{
            DesiredStateRepository, EventRepository, OperationRepository,
        };

        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(
            &pool,
            "vol-start-guard",
            "node-a",
            "local",
            "raw",
            None,
            1 << 20,
        )
        .await;
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name) VALUES ('vm-start-guard', 'vm-start-guard')",
        )
        .execute(&pool)
        .await
        .unwrap();
        accept(&pool, new_migration("vol-start-guard"))
            .await
            .expect("accept");
        // Race: the volume is re-attached to a VM while the copy is active.
        sqlx::query(
            "UPDATE volume_desired_state SET attached_vm_id = 'vm-start-guard' WHERE volume_id = 'vol-start-guard'",
        )
        .execute(&pool)
        .await
        .unwrap();

        let before: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'StartVm' AND resource_id = 'vm-start-guard'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let service = LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );
        let request = proto::StartVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: "op-start-guard".into(),
                requested_by: "tester".into(),
                target_node_id: "node-a".into(),
                desired_state_version: "1".into(),
                request_unix_ms: 1000,
            }),
            node_id: "node-a".into(),
            vm_id: "vm-start-guard".into(),
        };
        let error = service
            .start_vm(request, None)
            .await
            .expect_err("StartVm must be refused synchronously while a volume is migrating");
        match error {
            crate::error::ControlPlaneServiceError::ClusterApi { status, code, .. } => {
                assert_eq!(status, 409);
                assert_eq!(code, VOLUME_MIGRATION_IN_PROGRESS);
            }
            other => panic!("expected a 409 cluster-api refusal, got {other:?}"),
        }
        let after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'StartVm' AND resource_id = 'vm-start-guard'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            before, after,
            "the refused StartVm must not journal an accepted operation"
        );
    }

    #[tokio::test]
    async fn accept_time_attach_volume_guard_refuses_before_journaling_an_operation() {
        use crate::lifecycle::{LifecycleService, LifecycleServiceImplementation};
        use chv_controlplane_store::{
            DesiredStateRepository, EventRepository, OperationRepository,
        };

        let pool = create_test_pool().await;
        seed_node(&pool, "node-attach-guard").await;
        // The seeded inventory only advertises nfs; add local so the class
        // check passes and the migration guard is the refusal under test.
        sqlx::query(
            "UPDATE node_inventory SET storage_classes = '[\"nfs\",\"local\"]' WHERE node_id = 'node-attach-guard'",
        )
        .execute(&pool)
        .await
        .unwrap();
        seed_facts(&pool, "node-attach-guard", 1 << 40).await;
        seed_export(&pool, "exp-shared").await;
        seed_volume(
            &pool,
            "vol-attach-guard",
            "node-attach-guard",
            "local",
            "raw",
            None,
            1 << 20,
        )
        .await;
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name) VALUES ('vm-attach-guard', 'vm-attach-guard')",
        )
        .execute(&pool)
        .await
        .unwrap();
        accept(&pool, new_migration("vol-attach-guard"))
            .await
            .expect("accept");

        let before: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'AttachVolume' AND resource_id = 'vol-attach-guard'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let service = LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );
        let request = proto::AttachVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: "op-attach-guard".into(),
                requested_by: "tester".into(),
                target_node_id: "node-attach-guard".into(),
                desired_state_version: "1".into(),
                request_unix_ms: 1000,
            }),
            node_id: "node-attach-guard".into(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: "vol-attach-guard".into(),
                vm_id: "vm-attach-guard".into(),
                volume_spec_json: vec![],
            }),
            attachment_id: String::new(),
            online: false,
        };
        let error = service
            .attach_volume(request, None)
            .await
            .expect_err("AttachVolume must be refused synchronously while its volume migrates");
        match error {
            crate::error::ControlPlaneServiceError::ClusterApi { status, code, .. } => {
                assert_eq!(status, 409);
                assert_eq!(code, VOLUME_MIGRATION_IN_PROGRESS);
            }
            other => panic!("expected a 409 cluster-api refusal, got {other:?}"),
        }
        let after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'AttachVolume' AND resource_id = 'vol-attach-guard'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            before, after,
            "the refused AttachVolume must not journal an accepted operation"
        );
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-attach-guard'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached, None,
            "the refused AttachVolume must not optimistically record an attachment"
        );
    }

    async fn prepare_committing_row(
        pool: &StorePool,
        volume_id: &str,
        class_after_accept: &str,
        temp_locator: &str,
    ) -> VolumeMigrationRow {
        seed_node(pool, "node-a").await;
        seed_facts(pool, "node-a", 1 << 40).await;
        seed_export(pool, "exp-shared").await;
        seed_volume(pool, volume_id, "node-a", "local", "raw", None, 1 << 20).await;
        let accepted = accept(pool, new_migration(volume_id))
            .await
            .expect("accept");
        if class_after_accept != "local" {
            sqlx::query("UPDATE volumes SET storage_class = ?2 WHERE volume_id = ?1")
                .bind(volume_id)
                .bind(class_after_accept)
                .execute(pool)
                .await
                .unwrap();
        }
        sqlx::query(
            "UPDATE volume_migrations SET phase = 'committing', source_digest = 'sha256:aa', \
dest_digest = 'sha256:aa', temp_locator = ?2 WHERE operation_id = ?1",
        )
        .bind(&accepted.operation_id)
        .bind(temp_locator)
        .execute(pool)
        .await
        .unwrap();
        load(pool, &accepted.operation_id).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn finish_commit_replays_after_cp_restart_between_rename_and_swap() {
        let pool = create_test_pool().await;
        let temp = "/mnt/chv-shared/vol-replay.migr-deadbeef.img";
        let final_path = "/mnt/chv-shared/vol-replay.img";
        let row = prepare_committing_row(&pool, "vol-replay", "local", temp).await;
        let (mut client, calls, _dir) = spawn_migration_mock(final_path, None).await;

        finish_commit(&pool, &mut client, &row)
            .await
            .expect("journaled commit replay must complete the swap");

        let commits = calls.commits.lock().unwrap().clone();
        assert_eq!(commits.len(), 1);
        assert_eq!(
            commits[0],
            (
                "vol-replay".to_string(),
                temp.to_string(),
                "sha256:aa".to_string()
            ),
            "commit replay must carry the journaled temp locator and digest"
        );
        assert_eq!(
            calls.closes.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the copy session fence is closed only after the swap"
        );
        let state = volume_state(&pool, "vol-replay").await;
        assert_eq!(state, ("nfs".into(), "raw".into(), 1, 8));
        let export_ref: Option<String> =
            sqlx::query_scalar("SELECT export_ref FROM volumes WHERE volume_id = 'vol-replay'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(export_ref.as_deref(), Some("exp-shared"));
        let row = load(&pool, &row.operation_id).await.unwrap().unwrap();
        assert_eq!(row.phase, PHASE_COMPLETED);
        assert_eq!(row.final_locator.as_deref(), Some(final_path));
        assert_eq!(
            operation_status(&pool, &row.operation_id)
                .await
                .unwrap()
                .as_deref(),
            Some("Succeeded")
        );
    }

    #[tokio::test]
    async fn finish_commit_swap_failure_preserves_committed_final_and_closes_fence() {
        let pool = create_test_pool().await;
        let temp = "/mnt/chv-shared/vol-swapfail.migr-deadbeef.img";
        let final_path = "/mnt/chv-shared/vol-swapfail.img";
        let row = prepare_committing_row(&pool, "vol-swapfail", "ceph", temp).await;
        let (mut client, calls, _dir) = spawn_migration_mock(final_path, None).await;

        finish_commit(&pool, &mut client, &row)
            .await
            .expect("post-rename swap refusal is terminal, not retried forever");

        assert_eq!(calls.commits.lock().unwrap().len(), 1);
        assert_eq!(
            calls.closes.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the copy session fence must be closed best-effort after the swap refusal"
        );
        assert_eq!(
            calls.destroys.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a committed final must never be treated as a temp to destroy"
        );
        let stored = load(&pool, &row.operation_id).await.unwrap().unwrap();
        assert_eq!(stored.phase, PHASE_FAILED);
        assert_eq!(
            stored.error_code.as_deref(),
            Some(VOLUME_MIGRATION_ROLLBACK_INCOMPLETE)
        );
        assert_eq!(
            stored.final_locator.as_deref(),
            Some(final_path),
            "the preserved committed final must be journaled for operators"
        );
        assert!(stored.temp_destroyed_at.is_none());
        let message = stored.error_message.as_deref().unwrap_or("");
        assert!(!message.contains("/mnt/"), "{message}");
        assert_eq!(
            volume_state(&pool, "vol-swapfail").await,
            ("ceph".into(), "raw".into(), 0, 7)
        );
    }

    #[tokio::test]
    async fn finish_commit_checksum_refusal_keeps_temp_and_final_for_inspection() {
        let pool = create_test_pool().await;
        let temp = "/mnt/chv-shared/vol-checksum.migr-deadbeef.img";
        let final_path = "/mnt/chv-shared/vol-checksum.img";
        let row = prepare_committing_row(&pool, "vol-checksum", "local", temp).await;
        let (mut client, calls, _dir) =
            spawn_migration_mock(final_path, Some(VOLUME_MIGRATION_CHECKSUM_MISMATCH)).await;

        finish_commit(&pool, &mut client, &row)
            .await
            .expect("checksum refusal is terminal");
        assert_eq!(
            calls.cancels.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the copy is cancelled but not destroyed"
        );
        assert_eq!(
            calls.destroys.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a checksum mismatch must retain both artifacts for operator inspection"
        );
        let stored = load(&pool, &row.operation_id).await.unwrap().unwrap();
        assert_eq!(stored.phase, PHASE_FAILED);
        assert_eq!(
            stored.error_code.as_deref(),
            Some(VOLUME_MIGRATION_CHECKSUM_MISMATCH)
        );
        assert!(stored.final_locator.is_none());
        assert!(stored.temp_destroyed_at.is_none());
        assert_eq!(
            volume_state(&pool, "vol-checksum").await,
            ("local".into(), "raw".into(), 0, 7)
        );
    }
}
