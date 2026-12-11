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
    LeasePurpose, NodeRepository, StorePool, VolumeLeaseError, VolumeLeaseRepository,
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
        | VolumeLeaseError::Database(_)) => ChvError::Internal {
            reason: format!("volume lease operation failed: {other}"),
        },
    }
}

/// Read-only accept-time preflight (§5.7 step 1).
async fn preflight(
    pool: &StorePool,
    input: &NewVolumeMigration,
) -> Result<(VolumePreflightRow, chv_controlplane_store::NfsMountRecord), ChvError> {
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

    let record =
        crate::orchestrator::resolve_nfs_mount_record(pool, node_id, "volume migration preflight")
            .await
            .map_err(|error| match error {
                ChvError::InvalidArgument { reason, .. } => ChvError::BackendUnavailable {
                    backend: "nfs".to_string(),
                    reason,
                },
                other => other,
            })?;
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

    Ok((row, record))
}

/// Journal one operation and one `volume_migrations` row, then acquire the
/// destination `held` lease. Replays converge on the first operation.
pub async fn accept(
    pool: &StorePool,
    input: NewVolumeMigration,
) -> Result<AcceptedVolumeMigration, ChvError> {
    let (row, record) = preflight(pool, &input).await?;
    let node_id = row.node_id.clone().ok_or_else(|| ChvError::Internal {
        reason: "preflight returned a volume with no node".to_string(),
    })?;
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
            nfs_fsid, requested_by, created_at, updated_at
        ) VALUES (
            ?1, ?2, ?3, ?4, 'nfs', ?5, ?6, 'pending', ?7, ?8, ?9,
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
    let node = parse_node(&node_id)?;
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
    let row = load(pool, operation_id)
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

    // Re-resolve fresh facts. A missing/unmounted/stale export is retryable
    // (the operation stays on the retry curve); an identity that changed
    // from the accepted row is a terminal contract refusal.
    let record = crate::orchestrator::resolve_nfs_mount_record(
        pool,
        &row.node_id,
        "volume migration dispatch",
    )
    .await
    .map_err(|error| match error {
        ChvError::InvalidArgument { reason, .. } => ChvError::BackendUnavailable {
            backend: "nfs".to_string(),
            reason,
        },
        other => other,
    })?;
    if record.mount_path != row.nfs_mount_path || record.fsid != row.nfs_fsid {
        return terminal_failure(
            pool,
            None,
            &row,
            NFS_EXPORT_IDENTITY_MISMATCH,
            &format!(
                "export identity changed since accept: mount {} fsid {} (accepted {} / {})",
                record.mount_path, record.fsid, row.nfs_mount_path, row.nfs_fsid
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
        return terminal_failure(
            pool,
            None,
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

    let lease = current_lease(pool, &row).await?;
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
                None,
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

async fn current_lease(
    pool: &StorePool,
    row: &VolumeMigrationRow,
) -> Result<proto::VolumeMigrationLease, ChvError> {
    let volume = parse_volume(&row.volume_id)?;
    let node = parse_node(&row.node_id)?;
    let repo = VolumeLeaseRepository::new(pool.clone());
    let now = now_unix_ms();
    let lease = repo
        .get(&volume)
        .await
        .map_err(|e| lease_error(&row.volume_id, e))?
        .ok_or_else(|| {
            precondition(
                VOLUME_MIGRATION_NOT_READY,
                format!("volume {} has no live migration lease", row.volume_id),
            )
        })?;
    let lease = if lease.expires_unix_ms <= now {
        repo.renew(&volume, &node, lease.epoch, now)
            .await
            .map_err(|e| lease_error(&row.volume_id, e))?
    } else {
        lease
    };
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

    let node_repo = NodeRepository::new(pool.clone());
    let resolved = resolve_node_endpoint(&node_repo, agent_transport, &row.node_id).await?;
    let mut client = node_client_pool
        .get_or_connect(&row.node_id, &resolved)
        .await?;

    if row.phase == PHASE_COMMITTING {
        return finish_commit(pool, &mut client, &row).await;
    }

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
            // Keep the lease alive for the duration of the copy. The copy
            // writer is stord on this node; the row is the arbiter.
            let volume = parse_volume(&row.volume_id)?;
            let node = parse_node(&row.node_id)?;
            if let Some(epoch) = row.lease_epoch.and_then(|e| u64::try_from(e).ok()) {
                if let Err(error) = VolumeLeaseRepository::new(pool.clone())
                    .renew(&volume, &node, epoch, now_unix_ms())
                    .await
                {
                    warn!(
                        operation_id = %row.operation_id,
                        volume_id = %row.volume_id,
                        error = %error,
                        "failed to renew the volume migration lease; the copy continues and the authority is re-read on commit"
                    );
                }
            }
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
        )
        .await
    {
        Ok(commit) => commit,
        Err(error) if is_terminal_dispatch_error(&error) => {
            let code = error_code(&error, VOLUME_MIGRATION_ROLLBACK_INCOMPLETE);
            return terminal_failure(
                pool,
                Some(client),
                row,
                &code,
                &error.to_string(),
                true,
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
        return terminal_failure(
            pool,
            Some(client),
            row,
            &code,
            &error.to_string(),
            true,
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

/// Step 6's single transaction: switch the locator class/format/migratable,
/// bump the desired generation exactly once, and journal the committed final
/// locator with the compared digests.
///
/// A replay after a crash finds the volume already `nfs`/`raw`/`migratable`
/// and must not manufacture a second generation. Any other pre-commit class
/// state is `VOLUME_MIGRATION_ROLLBACK_INCOMPLETE` (the bytes were committed
/// to the export but the control plane refuses to claim the swap).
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
    let changed = sqlx::query(
        r#"
        UPDATE volumes SET
            storage_class = 'nfs',
            image_type = 'raw',
            migratable = 1,
            updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
        WHERE volume_id = ?
          AND COALESCE(storage_class, 'local') IN ('local','local-file','localdisk')
        "#,
    )
    .bind(&row.volume_id)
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
        let current: Option<(Option<String>, String, i64)> = sqlx::query_as(
            "SELECT storage_class, image_type, migratable FROM volumes WHERE volume_id = ?",
        )
        .bind(&row.volume_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to verify the locator swap: {e}"),
        })?;
        match current {
            Some((Some(class), image_type, migratable))
                if class == "nfs" && image_type == "raw" && migratable != 0 => {}
            other => {
                tx.rollback().await.ok();
                return Err(precondition(
                    VOLUME_MIGRATION_ROLLBACK_INCOMPLETE,
                    format!(
                        "volume {} was not in a local raw state at commit (found {other:?})",
                        row.volume_id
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
                        cleanup_message =
                            format!("{message}; temp {temp} could not be destroyed: {error}");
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
    // retry until TTL expiry.
    let volume = parse_volume(&row.volume_id)?;
    let node = parse_node(&row.node_id)?;
    if let Some(epoch) = row.lease_epoch.and_then(|e| u64::try_from(e).ok()) {
        if let Err(error) = VolumeLeaseRepository::new(pool.clone())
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

    fail_migration(
        pool,
        &row.operation_id,
        terminal_phase(outcome, &cleanup_code),
        &cleanup_code,
        &cleanup_message,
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
                "reaper could not resolve the copying node"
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
                "reaper could not connect to the copying node"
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

/// Convert the pending/terminal row into the BFF's status JSON shape. Kept
/// here so the read surface and the CLI cannot disagree about phase or
/// progress fields.
pub fn status_json(row: &VolumeMigrationRow) -> serde_json::Value {
    let percent = if row.total_bytes > 0 {
        (row.bytes_copied as f64 / row.total_bytes as f64 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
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
        "temp_locator": row.temp_locator,
        "final_locator": row.final_locator,
        "error_code": row.error_code,
        "error_message": row.error_message,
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

    async fn seed_facts(pool: &StorePool, node_id: &str, available: i64) {
        NfsMountRepository::new(pool.clone())
            .upsert(&NfsMountInput {
                node_id: NodeId::new(node_id).unwrap(),
                mount_path: "/mnt/chv-shared".into(),
                export_source: "10.0.0.5:/export/chv".into(),
                fsid: "00000000000000ab".into(),
                fstype: "nfs4".into(),
                version: "4.1".into(),
                options: Some("rw,vers=4.1,hard".into()),
                writable: true,
                sparse_capable: true,
                uid: None,
                gid: None,
                capacity_bytes: available,
                available_bytes: available,
                validated_unix_ms: chv_common::now_unix_ms(),
                status: NfsMountStatus::Ok,
                detail: None,
            })
            .await
            .expect("seed nfs facts");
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
        }
    }

    #[tokio::test]
    async fn accept_journals_one_operation_and_row_and_holds_the_lease() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_facts(&pool, "node-a", 1 << 40).await;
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
              expected_generation, capacity_bytes, phase, nfs_mount_path, nfs_fsid) \
             VALUES ('other-op', 'vol-1', 'node-a', 'local', 'nfs', 7, 1048576, 'pending', \
                     '/mnt/chv-shared', '00000000000000ab')",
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
            json["temp_locator"],
            "/mnt/chv-shared/vol-1.migr-deadbeef.img"
        );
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
        // A third party changed the class between accept and commit.
        seed_volume(&pool, "vol-1", "node-a", "ceph", "raw", None, 1 << 20).await;
        sqlx::query(
            "INSERT INTO volume_migrations \
             (operation_id, volume_id, node_id, source_class, target_class, \
              expected_generation, capacity_bytes, phase, nfs_mount_path, nfs_fsid) \
             VALUES ('op-1', 'vol-1', 'node-a', 'local', 'nfs', 7, 1048576, 'committing', \
                     '/mnt/chv-shared', '00000000000000ab')",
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
}
