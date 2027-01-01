//! Migration reaper: background task that detects and fails *stalled* migrations.
//!
//! A migration is not stuck merely because it has been running for a long time:
//! large VMs can legitimately copy for hours. The reaper therefore reaps on
//! **progress liveness** — a non-terminal migration whose `updated_at`
//! (refreshed by every agent progress report and every phase transition) has
//! not moved for the configured stall timeout. A healthy migration that has
//! been running for hours but is still reporting is left alone.
//!
//! Before the reaper resumes a source VM it confirms that the sender is no
//! longer live. Since #656 it first signals a bounded abort through the source
//! *and* destination agents' `MigrationControlService.CancelMigration` RPC
//! (`agent_cancel_pending`), so both detached task halves are stopped rather
//! than left writing/receiving. The RPC is best-effort: if an agent cannot be
//! reached the row stays pending and the next tick retries; a permanent agent
//! refusal is parked with `agent_cancel_last_error`. The resume path is still
//! conservative — the migration must already be terminal (the reaper's own
//! guarded update won), the cancel must be confirmed, no progress may have
//! arrived for at least `max(stall timeout, STALE_ROW_SECS)`, and the source
//! node must be reporting heartbeats. If any check fails the source VM is left
//! paused and an operator warning is logged rather than unpausing a VM
//! underneath a live sender.

use crate::migration::{SOURCE_NODE_HEARTBEAT_MAX_AGE_SECS, STALE_ROW_SECS};
use crate::migration_core::{
    core_operation_ids, validate_destination_core_observation,
    validate_migration_operation_response, validate_source_core_observation, MigrationLane,
    MigrationObservationExpectation, ValidatedMigrationObservation,
};
use crate::node_client::NodeClient;
use crate::node_client_pool::NodeClientPool;
use crate::node_endpoint::resolve_node_endpoint;
use crate::NodeRehomeService;
use chv_config::AgentTransportConfig;
use chv_controlplane_store::{
    MigrationRecord, MigrationRepository, NodeRepository, PendingAgentCancel, StorePool,
};
use chv_errors::ChvError;
use control_plane_node_api::control_plane_node_api as node_proto;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Default stall timeout: how long a migration may go without any progress
/// update before it is considered stalled. This is deliberately generous
/// enough for multi-hour bulk copies; it is *not* a total-runtime cap.
const DEFAULT_MIGRATION_STALL_TIMEOUT_SECS: i64 = 7200;

/// How often the reaper scans for stalled migrations.
const REAPER_INTERVAL_SECS: u64 = 60;

/// Upper bound on agent cancels attempted per tick. Each attempt is also
/// time-bounded, so one unreachable node cannot stall the reap loop.
const PENDING_CANCEL_BATCH: i64 = 8;

/// Per-call bound for `CancelMigration`. The shared node-client timeout is
/// 30s, which is too long for a best-effort side channel that already has a
/// durable retry queue behind it. The same bound wraps `get_or_connect` so a
/// wedged-but-listening agent socket cannot stall the whole reap loop.
const PENDING_CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a confirmed agent cancel must settle before the source VM may be
/// auto-resumed. The agent reports `Completed` through a best-effort pending
/// queue drained on its ~5 s tick, so an immediate resume in the same reaper
/// tick could race a terminal report that would have blocked it.
const AGENT_CANCEL_SETTLE_SECS: i64 = 30;

/// Serialises resume drains within the process.
///
/// The durable claim (see [`MigrationReaper::claim_pending_resume`]) is the
/// cross-process guard; this lock closes the in-process window where a second
/// pass scans a row the first pass is already resuming and would treat its
/// `resuming` state as crash-stranded. A crashed pass releases the lock, so
/// the SQL reclaim path still recovers the row on the next tick.
///
/// Known limitation (accepted, not solved here): the SQL claim is a
/// compare-and-swap, not a lease. A second control-plane process sharing the
/// database can reclaim a `resuming` row that the first process is still
/// actively resuming, because there is no cross-process heartbeat/expiry to
/// distinguish "in flight" from "crash-stranded". Correctness therefore
/// requires a single active control plane (the supported topology); a
/// distributed lease is deliberately out of scope.
fn drain_pass_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Background task that reaps migrations which have stopped making progress.
pub struct MigrationReaper {
    pool: StorePool,
    interval: Duration,
    stall_timeout_secs: i64,
    node_client_pool: NodeClientPool,
    agent_transport: AgentTransportConfig,
    pending_cancel_timeout: Duration,
    node_rehome_service: Option<NodeRehomeService>,
}

impl MigrationReaper {
    pub fn new(
        pool: StorePool,
        node_client_pool: NodeClientPool,
        agent_transport: impl Into<AgentTransportConfig>,
    ) -> Self {
        Self {
            pool,
            interval: Duration::from_secs(REAPER_INTERVAL_SECS),
            stall_timeout_secs: DEFAULT_MIGRATION_STALL_TIMEOUT_SECS,
            node_client_pool,
            agent_transport: agent_transport.into(),
            pending_cancel_timeout: PENDING_CANCEL_TIMEOUT,
            node_rehome_service: None,
        }
    }

    /// Override the no-progress timeout (seconds). Values below one second are
    /// clamped to one second so the SQL predicate can never mean "now".
    pub fn with_timeout_secs(mut self, stall_timeout_secs: i64) -> Self {
        self.stall_timeout_secs = stall_timeout_secs.max(1);
        self
    }

    /// Override the per-call bound for agent cancels (tests use a short value;
    /// production keeps [`PENDING_CANCEL_TIMEOUT`]).
    pub fn with_pending_cancel_timeout(mut self, timeout: Duration) -> Self {
        self.pending_cancel_timeout = timeout.max(Duration::from_millis(1));
        self
    }

    /// Wire the P7-6 node re-home observation hook into each reaper tick.
    pub fn with_node_rehome_service(mut self, node_rehome_service: NodeRehomeService) -> Self {
        self.node_rehome_service = Some(node_rehome_service);
        self
    }

    /// Run the reaper loop until shutdown is signalled.
    pub async fn run(self, mut shutdown_rx: tokio::sync::watch::Receiver<()>) {
        info!(
            "migration reaper starting (interval={}s, stall_timeout={}s)",
            self.interval.as_secs(),
            self.stall_timeout_secs
        );

        let mut interval = tokio::time::interval(self.interval);
        loop {
            tokio::select! {
                _ = interval.tick() => {}
                _ = shutdown_rx.changed() => {
                    info!("migration reaper shutting down");
                    break;
                }
            }
            self.tick_once().await;
        }
    }

    async fn tick_once(&self) {
        // Cancel first: a resume must never unpause the source VM while a
        // detached sender may still be streaming. Rows failed later in
        // this tick stay `agent_cancel_pending` and their resume is gated
        // until a subsequent tick confirms the cancel.
        if let Err(e) = self.drain_pending_agent_cancels().await {
            warn!(error = %e, "migration reaper agent-cancel drain failed");
        }
        // P7-5: Core cleanup retries run before cancel retries so a row
        // already parked cleanup-pending is handled exactly once per tick
        // by its owner-scoped cleanup path. Both drains are lane-gated in
        // the store and never fall back to legacy cancel/resume.
        if let Err(e) = self.drain_pending_core_cleanup().await {
            warn!(error = %e, "migration reaper Core cleanup drain failed");
        }
        if let Err(e) = self.drain_pending_core_cancels().await {
            warn!(error = %e, "migration reaper Core cancel drain failed");
        }
        if let Err(e) = self.reap_stuck_migrations().await {
            warn!(error = %e, "migration reaper tick failed");
        }
        self.observe_node_rehome_outcomes().await;
        let released = self.release_orphaned_handoff_tickets_lane_aware().await;
        if released > 0 {
            info!(
                released,
                "migration reaper: released orphaned handoff tickets"
            );
        }
    }

    async fn observe_node_rehome_outcomes(&self) {
        let Some(service) = self.node_rehome_service.as_ref() else {
            return;
        };
        let now_ms = chv_common::now_unix_ms();
        match service.observe_outcomes(now_ms).await {
            Ok(report) => {
                tracing::debug!(
                    now_ms,
                    observed = report.observed_entries,
                    converged = report.converged_entries,
                    driven = report.driven_entries,
                    blocked = report.blocked_entries,
                    completed = report.completed_plans,
                    reconciled = report.reconciled_bindings,
                    errors = report.errors,
                    "migration reaper node re-home observation completed"
                );
            }
            Err(error) => {
                metrics::counter!("migration_reaper_node_rehome_observe_errors_total").increment(1);
                tracing::warn!(error = %error, "migration reaper node re-home observation failed");
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn tick_once_for_test(&self) {
        self.tick_once().await;
    }

    /// P7-5: lane-aware orphaned handoff ticket sweep.
    ///
    /// This mirrors the shared legacy sweep (same terminal phases, same
    /// owner-scoped release) but excludes any operation id that has a Core or
    /// unknown-lane migration row. A Core row's ticket cleanup is owned by its
    /// durable pre-send/forward recovery path and must never be released by a
    /// lane-agnostic terminal-row sweep. The decision and release happen inside
    /// one `BEGIN IMMEDIATE` transaction so a retry cannot reuse an operation
    /// id and prepare a fresh ticket in between.
    async fn release_orphaned_handoff_tickets_lane_aware(&self) -> usize {
        let operations: Vec<(String,)> = match sqlx::query_as(
            r#"SELECT DISTINCT l.handoff_operation_id
                 FROM volume_lease l
                WHERE l.released_unix_ms IS NULL
                  AND l.state = 'handoff_prepared'
                  AND l.handoff_released_unix_ms IS NULL
                  AND l.handoff_operation_id IS NOT NULL
                  AND NOT EXISTS (
                        SELECT 1 FROM migrations m
                         WHERE (m.destination_core_operation_id = l.handoff_operation_id
                                OR (m.operation_id = l.handoff_operation_id
                                    AND (m.phase NOT IN
                                             ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                                         OR COALESCE(m.migration_lane, '') != 'legacy')))
                  )"#,
        )
        .fetch_all(&self.pool)
        .await
        {
            Ok(rows) => rows,
            Err(e) => {
                warn!(
                    error = %e,
                    "failed to list orphaned handoff tickets for lane-aware cleanup"
                );
                return 0;
            }
        };
        let mut released = 0usize;
        for (operation_id,) in operations {
            match self
                .release_orphaned_handoff_tickets_for_legacy_operation(&operation_id)
                .await
            {
                Ok(count) => {
                    if count > 0 {
                        info!(
                            operation_id = %operation_id,
                            released = count,
                            "released handoff tickets left by a terminal legacy migration"
                        );
                    }
                    released += count;
                }
                Err(e) => warn!(
                    operation_id = %operation_id,
                    error = %e,
                    "failed to release an orphaned handoff ticket; retrying next sweep"
                ),
            }
        }
        released
    }

    /// Release one operation id's live prepared tickets inside a
    /// `BEGIN IMMEDIATE` transaction, repeating the orphan + legacy-lane
    /// predicate so a concurrent retry cannot lose its fresh ticket.
    async fn release_orphaned_handoff_tickets_for_legacy_operation(
        &self,
        operation_id: &str,
    ) -> Result<usize, sqlx::Error> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            r#"SELECT volume_id, handoff_destination_node_id, handoff_epoch
                 FROM volume_lease
                WHERE released_unix_ms IS NULL
                  AND state = 'handoff_prepared'
                  AND handoff_released_unix_ms IS NULL
                  AND handoff_operation_id = ?
                  AND NOT EXISTS (
                        SELECT 1 FROM migrations m
                         WHERE (m.destination_core_operation_id = ?
                                OR (m.operation_id = ?
                                    AND (m.phase NOT IN
                                             ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                                         OR COALESCE(m.migration_lane, '') != 'legacy')))
                  )"#,
        )
        .bind(operation_id)
        .bind(operation_id)
        .bind(operation_id)
        .fetch_all(&mut *tx)
        .await?;
        let now_ms = chv_common::now_unix_ms();
        let mut released = 0usize;
        for (volume_id, destination, epoch) in rows {
            let result = sqlx::query(
                r#"UPDATE volume_lease
                      SET state = 'held',
                          handoff_released_unix_ms = ?,
                          handoff_release_reason = ?
                    WHERE volume_id = ?
                      AND released_unix_ms IS NULL
                      AND state = 'handoff_prepared'
                      AND handoff_destination_node_id = ?
                      AND handoff_epoch = ?
                      AND handoff_operation_id = ?"#,
            )
            .bind(now_ms)
            .bind("orphaned handoff ticket sweep")
            .bind(&volume_id)
            .bind(&destination)
            .bind(epoch)
            .bind(operation_id)
            .execute(&mut *tx)
            .await?;
            released += usize::try_from(result.rows_affected()).unwrap_or(0);
        }
        tx.commit().await?;
        Ok(released)
    }

    #[cfg(test)]
    pub(crate) async fn reap_stuck_migrations_for_test(&self) -> Result<(), ChvError> {
        self.reap_stuck_migrations().await
    }

    /// Find non-terminal migrations with no progress for the stall timeout and
    /// mark them Failed.
    ///
    /// The predicate uses `updated_at`, not `started_at`: a migration running
    /// for more than the timeout is healthy as long as it keeps reporting.
    async fn reap_stuck_migrations(&self) -> Result<(), ChvError> {
        let stalled: Vec<StuckMigrationRow> = sqlx::query_as(
            r#"
            SELECT
                m.migration_id,
                m.operation_id,
                m.vm_id,
                m.source_node_id,
                m.destination_node_id,
                m.mode,
                m.phase,
                m.started_at,
                m.updated_at AS last_progress_at,
                m.interrupted_from_phase,
                m.interrupted_at,
                m.reaper_resume_state,
                m.reaper_resume_attempts,
                m.send_invoked_at,
                CAST(
                    (julianday('now') - julianday(m.started_at)) * 86400
                    AS INTEGER
                ) AS started_age_secs,
                CAST(
                    (julianday('now') - julianday(m.updated_at)) * 86400
                    AS INTEGER
                ) AS stalled_secs
            FROM migrations m
            WHERE m.phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
              AND m.updated_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ? || ' seconds')
            "#,
        )
        .bind(format!("-{}", self.stall_timeout_secs))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("migration reaper: failed to query stalled migrations: {e}"),
        })?;

        let candidates = stalled.len();
        let mut reaped = 0usize;
        for row in &stalled {
            // A long-running migration never reaches this branch while it is
            // reporting; only the absence of progress does. Log both ages so
            // operators can tell a genuine stall from a slow-but-healthy move.
            warn!(
                migration_id = %row.migration_id,
                operation_id = %row.operation_id,
                vm_id = %row.vm_id,
                phase = %row.phase,
                started_at = %row.started_at,
                last_progress_at = %row.last_progress_at,
                started_age_secs = row.started_age_secs,
                stalled_secs = row.stalled_secs,
                stall_timeout_secs = self.stall_timeout_secs,
                "migration reaper: migration stalled (no progress within timeout); force-failing"
            );

            // Resolve the persisted lane from a fresh row before any
            // mutation. Unknown lanes fail closed with no mutation and are
            // never reinterpreted as legacy. A missing row was already
            // terminal/deleted between the scan and this pass.
            let lane = match MigrationRepository::new(self.pool.clone())
                .get(&row.migration_id)
                .await
            {
                Ok(Some(record)) => match MigrationLane::from_persisted(&record.migration_lane) {
                    Ok(lane) => lane,
                    Err(error) => {
                        warn!(
                            migration_id = %row.migration_id,
                            lane = %safe_lane_for_log(&record.migration_lane),
                            error = %error,
                            "migration reaper: refusing unknown persisted migration lane; no mutation performed"
                        );
                        continue;
                    }
                },
                Ok(None) => {
                    info!(
                        migration_id = %row.migration_id,
                        "migration reaper: candidate row disappeared before reap; leaving unchanged"
                    );
                    continue;
                }
                Err(error) => {
                    warn!(
                        migration_id = %row.migration_id,
                        error = %error,
                        "migration reaper: failed to re-read migration lane"
                    );
                    continue;
                }
            };

            // Guarded update: if a progress report landed between the SELECT
            // and this UPDATE the row's `updated_at` is fresh and the update
            // affects zero rows. Never fail a migration that just progressed.
            let failed = match self.fail_migration(row).await {
                Ok(failed) => failed,
                Err(e) => {
                    warn!(
                        migration_id = %row.migration_id,
                        error = %e,
                        "migration reaper: failed to update migration record"
                    );
                    continue;
                }
            };
            if !failed {
                info!(
                    migration_id = %row.migration_id,
                    "migration reaper: progress arrived before the reap landed; leaving migration running"
                );
                continue;
            }
            reaped += 1;

            match lane {
                MigrationLane::Legacy => {
                    // E09 §9.1: a shared migration reaped before the send marker
                    // leaves the destination's non-writable tickets behind. Release
                    // them now — the source keeps renewing its own row, so an
                    // abandoned ticket would never expire and would wedge every
                    // later migration of the same volumes.
                    if row.mode == "shared_storage_memory" && row.send_invoked_at.is_none() {
                        crate::migration_shared::release_stale_handoff_tickets(
                            &self.pool,
                            &row.vm_id,
                            &row.destination_node_id,
                            &row.operation_id,
                        )
                        .await;
                        // The destination standby was created before the transfer
                        // started and was never booted. Leaving it would own the VM id
                        // on the destination and collide with the next attempt.
                        crate::migration_shared::delete_pre_send_standby(
                            &self.pool,
                            &self.node_client_pool,
                            &self.agent_transport,
                            &row.vm_id,
                            &row.destination_node_id,
                            &row.operation_id,
                        )
                        .await;
                    }

                    // Also fail the parent operation so it doesn't stay in Running forever
                    if let Err(e) = self
                        .fail_operation(&row.operation_id, row.send_invoked_at.is_some())
                        .await
                    {
                        warn!(
                            operation_id = %row.operation_id,
                            error = %e,
                            "migration reaper: failed to update operation record"
                        );
                    }
                }
                MigrationLane::Core => {
                    // Core recovery is entirely lane-local: `fail_migration`
                    // handled durable pre-send cleanup or post-send NeedsAttention
                    // parking and its truthful operation result. Never run the
                    // legacy shared cleanup or legacy agent-task path here.
                }
            }
        }

        if reaped > 0 {
            metrics::counter!("migration_reaper_reaped_total").increment(reaped as u64);
            metrics::counter!("migration_reaper_stalled_total").increment(reaped as u64);
            info!(
                count = reaped,
                candidates, "migration reaper: reaped stalled migrations"
            );
        }

        // Resume is a separate, durable pass: the reap is final (the row is
        // terminal and will never be scanned again), so every unresolved
        // resume must be retried on subsequent ticks. Throttling, the
        // quiescence gate, and node liveness are re-evaluated each time.
        self.drain_pending_resumes().await?;

        Ok(())
    }

    /// Signal the source *and* destination agents to abort detached migration
    /// tasks whose control-plane owner is gone (#656).
    ///
    /// A row is queued when restart recovery / a terminal transition / the
    /// reap ends control-plane ownership. `cancelled=false` (`not_tracked`) is
    /// success: the agent has no task, which is exactly what an agent restart
    /// leaves behind. A transport error keeps the row pending, and the attempt
    /// marker rotates it behind untouched rows so a dead node cannot starve
    /// the queue. A permanent refusal (`Unimplemented` for a core-managed or
    /// pre-#656 agent, `InvalidArgument` for a misrouted request) parks the row
    /// with `agent_cancel_last_error` instead of retrying forever.
    async fn drain_pending_agent_cancels(&self) -> Result<(), ChvError> {
        let repo = MigrationRepository::new(self.pool.clone());
        let rows = repo
            .list_pending_agent_cancels(PENDING_CANCEL_BATCH)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("migration reaper: failed to list pending agent cancels: {e}"),
            })?;
        if rows.is_empty() {
            return Ok(());
        }

        let mut confirmed = 0usize;
        for row in rows {
            // Count the attempt before contacting any node: connection
            // failures and timeouts must also move this row to the back.
            if let Err(e) = repo.record_agent_cancel_attempt(&row.migration_id).await {
                warn!(
                    migration_id = %row.migration_id,
                    error = %e,
                    "migration reaper: failed to record agent-cancel attempt"
                );
            }

            // Both agents register a detached task under the same
            // `operation_id`; a cancel that only reaches the source leaves the
            // destination receiver (and its allocated port) alive.
            let mut nodes: Vec<&str> = vec![row.source_node_id.as_str()];
            if row.destination_node_id != row.source_node_id {
                nodes.push(row.destination_node_id.as_str());
            }

            let mut retry = false;
            let mut permanent: Option<String> = None;
            for node_id in nodes {
                match self.cancel_on_node(&row, node_id).await {
                    NodeCancelOutcome::Confirmed { cancelled, outcome } => {
                        metrics::counter!(
                            "chv_migration_agent_cancel_total",
                            "outcome" => outcome.clone()
                        )
                        .increment(1);
                        info!(
                            migration_id = %row.migration_id,
                            operation_id = %row.operation_id,
                            node_id = %node_id,
                            attempts = row.agent_cancel_attempts + 1,
                            cancelled,
                            outcome = %outcome,
                            "migration reaper: detached migration task cancel confirmed"
                        );
                    }
                    NodeCancelOutcome::Retry { reason } => {
                        retry = true;
                        metrics::counter!(
                            "chv_migration_agent_cancel_failures_total",
                            "reason" => reason
                        )
                        .increment(1);
                    }
                    NodeCancelOutcome::Permanent { reason } => {
                        permanent = Some(reason);
                    }
                }
            }

            if let Some(reason) = permanent {
                if retry {
                    // At least one endpoint still owes an attempt (it was
                    // unreachable/timed out). Parking now would abandon a
                    // detached task that a later attempt could still cancel.
                    // Keep the refusal observable even though it is not yet
                    // terminal.
                    metrics::counter!(
                        "chv_migration_agent_cancel_failures_total",
                        "reason" => "permanent"
                    )
                    .increment(1);
                    warn!(
                        migration_id = %row.migration_id,
                        operation_id = %row.operation_id,
                        attempts = row.agent_cancel_attempts + 1,
                        reason = %reason,
                        "migration reaper: one agent permanently refused the cancel but another endpoint is retryable; keeping the row pending"
                    );
                } else {
                    // Keep the reason operator-visible, but never claim
                    // success: `agent_cancel_confirmed_at` is deliberately
                    // left NULL.
                    if let Err(e) = repo.abandon_agent_cancel(&row.migration_id, &reason).await {
                        warn!(
                            migration_id = %row.migration_id,
                            error = %e,
                            "migration reaper: failed to park permanently refused agent cancel"
                        );
                    }
                    metrics::counter!(
                        "chv_migration_agent_cancel_failures_total",
                        "reason" => "permanent"
                    )
                    .increment(1);
                    warn!(
                        migration_id = %row.migration_id,
                        operation_id = %row.operation_id,
                        attempts = row.agent_cancel_attempts + 1,
                        reason = %reason,
                        "migration reaper: agent permanently refused the cancel; parking row for operator review"
                    );
                    continue;
                }
            }

            if retry {
                warn!(
                    migration_id = %row.migration_id,
                    operation_id = %row.operation_id,
                    attempts = row.agent_cancel_attempts + 1,
                    "migration reaper: at least one agent could not be signalled; will retry"
                );
                continue;
            }

            if let Err(e) = repo.confirm_agent_cancel(&row.migration_id).await {
                // Both agents aborted the tasks, but we could not persist it.
                // Retrying is harmless (the agents report `not_tracked`);
                // surface the store failure.
                warn!(
                    migration_id = %row.migration_id,
                    error = %e,
                    "migration reaper: agent cancels succeeded but confirmation could not be recorded"
                );
                continue;
            }
            confirmed += 1;
        }

        if confirmed > 0 {
            info!(
                count = confirmed,
                "migration reaper: confirmed detached migration task cancels"
            );
        }
        Ok(())
    }

    /// Signal one endpoint of a migration. Never panics; every failure is
    /// classified as retryable or permanent so the drain stays bounded.
    async fn cancel_on_node(&self, row: &PendingAgentCancel, node_id: &str) -> NodeCancelOutcome {
        let node_repo = NodeRepository::new(self.pool.clone());
        let resolved = match resolve_node_endpoint(&node_repo, &self.agent_transport, node_id).await
        {
            Ok(resolved) => resolved,
            Err(e) => {
                warn!(
                    migration_id = %row.migration_id,
                    node_id = %node_id,
                    error = %e,
                    "migration reaper: cannot resolve agent endpoint for pending cancel"
                );
                return if matches!(e, ChvError::InvalidArgument { .. }) {
                    NodeCancelOutcome::Permanent {
                        reason: "invalid source/destination node id or endpoint".to_string(),
                    }
                } else {
                    NodeCancelOutcome::Retry {
                        reason: "resolve_error",
                    }
                };
            }
        };

        // The connect handshake is part of the bounded work: a socket that
        // accepts but never completes HTTP/2 must not stall the reap loop.
        let client = match tokio::time::timeout(
            self.pending_cancel_timeout,
            self.node_client_pool.get_or_connect(node_id, &resolved),
        )
        .await
        {
            Ok(Ok(client)) => client,
            Ok(Err(e)) => {
                warn!(
                    migration_id = %row.migration_id,
                    node_id = %node_id,
                    attempts = row.agent_cancel_attempts + 1,
                    error = %e,
                    "migration reaper: agent unreachable for pending cancel; will retry"
                );
                return NodeCancelOutcome::Retry {
                    reason: "unreachable",
                };
            }
            Err(_) => {
                warn!(
                    migration_id = %row.migration_id,
                    node_id = %node_id,
                    attempts = row.agent_cancel_attempts + 1,
                    timeout_secs = self.pending_cancel_timeout.as_secs(),
                    "migration reaper: agent connect timed out for pending cancel; will retry"
                );
                return NodeCancelOutcome::Retry {
                    reason: "connect_timeout",
                };
            }
        };

        let mut client = client;
        let result = tokio::time::timeout(
            self.pending_cancel_timeout,
            client.cancel_migration(node_id, &row.operation_id, &row.migration_id),
        )
        .await;

        match result {
            Ok(Ok(response)) => NodeCancelOutcome::Confirmed {
                cancelled: response.cancelled,
                outcome: if response.cancelled {
                    "cancelled".to_string()
                } else {
                    "not_tracked".to_string()
                },
            },
            Ok(Err(ChvError::Unimplemented { .. })) => {
                warn!(
                    migration_id = %row.migration_id,
                    node_id = %node_id,
                    "migration reaper: agent does not implement CancelMigration (core-managed or pre-#656)"
                );
                NodeCancelOutcome::Permanent {
                    reason: "agent does not implement CancelMigration".to_string(),
                }
            }
            Ok(Err(ChvError::InvalidArgument { reason, .. })) => {
                warn!(
                    migration_id = %row.migration_id,
                    node_id = %node_id,
                    reason = %reason,
                    "migration reaper: agent rejected the cancel as invalid"
                );
                NodeCancelOutcome::Permanent {
                    reason: format!("agent rejected cancel: {reason}"),
                }
            }
            Ok(Err(e)) => {
                warn!(
                    migration_id = %row.migration_id,
                    node_id = %node_id,
                    attempts = row.agent_cancel_attempts + 1,
                    error = %e,
                    "migration reaper: agent cancel failed; will retry"
                );
                NodeCancelOutcome::Retry {
                    reason: "rpc_error",
                }
            }
            Err(_) => {
                warn!(
                    migration_id = %row.migration_id,
                    node_id = %node_id,
                    attempts = row.agent_cancel_attempts + 1,
                    timeout_secs = self.pending_cancel_timeout.as_secs(),
                    "migration reaper: agent cancel timed out; will retry"
                );
                NodeCancelOutcome::Retry { reason: "timeout" }
            }
        }
    }

    /// P7-5: retry owner-scoped Core pre-send cleanup rows.
    ///
    /// Only a row with immutable Core fences and a provable pre-send /
    /// pre-receiver-ready boundary is contacted or mutated. Ticket release is
    /// always scoped to this migration's operation id, followed by fresh
    /// destination/source observations proving staging tombstone/absence and a
    /// running source. Success clears `core_cleanup_pending`; a cancellation
    /// that was parked `blocked` is confirmed only from the fresh observation.
    /// Any failure keeps `core_cleanup_pending`/`NeedsAttention` and never
    /// confirms cancellation or falls back to legacy cleanup/resume.
    ///
    /// Before any cancel/cleanup, both Core role records are strictly observed
    /// through `GetOperationStatus`. Validated proof of the durable
    /// send/receiver-ready boundary parks the row `NeedsAttention` without
    /// cancel, ticket release, VM/staging cleanup, rollback, or source resume;
    /// unavailable/invalid observations keep the existing fail-closed pre-send
    /// path. After a cancel/cleanup failure the roles are re-observed before
    /// parking a cleanup failure.
    async fn drain_pending_core_cleanup(&self) -> Result<(), ChvError> {
        let repo = MigrationRepository::new(self.pool.clone());
        let rows = repo
            .list_core_cleanup_pending(PENDING_CANCEL_BATCH)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("migration reaper: failed to list pending Core cleanup rows: {e}"),
            })?;
        if rows.is_empty() {
            return Ok(());
        }

        for pending in rows {
            let record = match repo.get(&pending.migration_id).await {
                Ok(Some(record)) => record,
                Ok(None) => continue,
                Err(e) => {
                    warn!(
                        migration_id = %pending.migration_id,
                        error = %e,
                        "migration reaper: failed to re-read pending Core cleanup row"
                    );
                    continue;
                }
            };
            if record.migration_lane != MigrationLane::Core.as_str() || record.phase == "Completed"
            {
                continue;
            }
            let fences = match load_core_reaper_fences(&self.pool, &record).await {
                Ok(fences) => fences,
                Err(error) => {
                    self.park_core_cancel_fence_failure(&record, &error.to_string())
                        .await?;
                    continue;
                }
            };
            if core_cancel_boundary_reached(&record) {
                self.park_core_cancel_post_boundary(&record).await?;
                continue;
            }
            // Strictly observe both Core role records before any cancel or
            // cleanup. A validated at/past-send or receiver-ready observation
            // parks immediately without any agent cancel, ticket release, or
            // VM/staging cleanup. Unavailable/invalid observations are not
            // proof and keep the existing fail-closed pre-send path.
            if let Some(proof) = self
                .observe_core_migration_post_boundary(&record, &fences)
                .await
            {
                self.park_core_observed_post_boundary(&record, &proof)
                    .await?;
                continue;
            }
            let cancel_requested = record.cancel_requested_at.is_some()
                || matches!(record.core_cancel_state.as_str(), "requested" | "blocked");
            match self.request_core_cancel_cleanup(&record).await {
                Ok(CoreCleanupAttempt::ObservedPostBoundary {
                    record: fresh,
                    proof,
                }) => {
                    self.park_core_observed_post_boundary(&fresh, &proof)
                        .await?;
                    continue;
                }
                Ok(CoreCleanupAttempt::Completed { observed_at }) => {
                    let fresh = match repo.get(&record.migration_id).await {
                        Ok(Some(fresh)) => fresh,
                        Ok(None) => continue,
                        Err(e) => {
                            warn!(
                                migration_id = %record.migration_id,
                                error = %e,
                                "migration reaper: failed to re-read Core cleanup row after proof"
                            );
                            continue;
                        }
                    };
                    if core_cancel_boundary_reached(&fresh) {
                        self.park_core_cancel_post_boundary(&fresh).await?;
                        continue;
                    }
                    let terminal = matches!(
                        fresh.phase.as_str(),
                        "Failed" | "RolledBack" | "NeedsAttention" | "Completed"
                    );
                    if !terminal {
                        let (terminal_phase, error_message, code, operation_message) =
                            if cancel_requested {
                                let message = format!(
                                    "MIGRATION_CANCELLED: Core migration {} cancelled before \
                                     send after durable pre-send cleanup proof",
                                    fresh.migration_id
                                );
                                (
                                    "RolledBack",
                                    message.clone(),
                                    "MIGRATION_CANCELLED",
                                    message,
                                )
                            } else {
                                let reason = fresh
                                    .core_cleanup_error
                                    .as_deref()
                                    .unwrap_or("core pre-send cleanup completed");
                                let message = format!(
                                    "MIGRATION_FAILED: Core migration {} pre-send cleanup \
                                     completed after prior failure: {reason}",
                                    fresh.migration_id
                                );
                                ("Failed", message.clone(), "MIGRATION_FAILED", message)
                            };
                        let updated = self
                            .finalize_core_pre_send_cleanup_terminal(
                                &fresh,
                                terminal_phase,
                                &error_message,
                                cancel_requested,
                            )
                            .await?;
                        if !updated {
                            info!(
                                migration_id = %fresh.migration_id,
                                "migration reaper: Core cleanup finalize lost a race; leaving \
                                 row for its owner/reaper convergence"
                            );
                            continue;
                        }
                        if cancel_requested {
                            if let Err(e) = repo
                                .confirm_core_cancel_from_observation(
                                    &fresh.migration_id,
                                    &observed_at,
                                )
                                .await
                            {
                                warn!(
                                    migration_id = %fresh.migration_id,
                                    error = %e,
                                    "migration reaper: failed to confirm Core cancellation from \
                                     cleanup observation"
                                );
                            }
                        }
                        if let Err(e) = self
                            .fail_core_operation(&fresh.operation_id, code, &operation_message)
                            .await
                        {
                            warn!(
                                operation_id = %fresh.operation_id,
                                error = %e,
                                "migration reaper: failed to update Core operation after cleanup"
                            );
                        }
                        info!(
                            migration_id = %fresh.migration_id,
                            phase = terminal_phase,
                            "migration reaper: completed Core pre-send cleanup retry"
                        );
                    } else {
                        // A previously parked row may already be terminal
                        // (`NeedsAttention`). The fresh proof still lets us
                        // clear the pending marker and confirm a cancellation
                        // that was blocked, without resurrecting/changing the
                        // terminal phase.
                        if let Err(e) = repo.clear_core_cleanup_pending(&fresh.migration_id).await {
                            warn!(
                                migration_id = %fresh.migration_id,
                                error = %e,
                                "migration reaper: failed to clear Core cleanup pending marker"
                            );
                        }
                        if matches!(fresh.core_cancel_state.as_str(), "requested" | "blocked") {
                            if let Err(e) = repo
                                .confirm_core_cancel_from_observation(
                                    &fresh.migration_id,
                                    &observed_at,
                                )
                                .await
                            {
                                warn!(
                                    migration_id = %fresh.migration_id,
                                    error = %e,
                                    "migration reaper: failed to confirm parked Core cancellation \
                                     from cleanup observation"
                                );
                            }
                        }
                        let code = if cancel_requested {
                            "MIGRATION_CANCELLED"
                        } else {
                            "MIGRATION_FAILED"
                        };
                        let message = format!(
                            "{code}: Core migration {} pre-send cleanup completed after prior \
                             failure",
                            fresh.migration_id
                        );
                        // Guarded to non-terminal operation rows: a prior
                        // truthful failure reason is never overwritten.
                        if let Err(e) = self
                            .fail_core_operation(&fresh.operation_id, code, &message)
                            .await
                        {
                            warn!(
                                operation_id = %fresh.operation_id,
                                error = %e,
                                "migration reaper: failed to update parked Core operation after \
                                 cleanup"
                            );
                        }
                        info!(
                            migration_id = %fresh.migration_id,
                            "migration reaper: cleared Core cleanup pending after durable proof"
                        );
                    }
                }
                Err(cleanup_error) => {
                    let fresh = match repo.get(&record.migration_id).await {
                        Ok(Some(fresh)) => fresh,
                        Ok(None) => continue,
                        Err(e) => {
                            warn!(
                                migration_id = %record.migration_id,
                                error = %e,
                                "migration reaper: failed to re-read Core cleanup row after failure"
                            );
                            continue;
                        }
                    };
                    if core_cancel_boundary_reached(&fresh) {
                        self.park_core_cancel_post_boundary(&fresh).await?;
                        continue;
                    }
                    // The role may have crossed the boundary after the
                    // pre-check but during/after the cancel RPC. Re-observe
                    // strictly before parking a cleanup failure; only a
                    // validated proof parks post-boundary.
                    if let Some(proof) = self
                        .observe_core_migration_post_boundary_for_fresh(&fresh)
                        .await
                    {
                        self.park_core_observed_post_boundary(&fresh, &proof)
                            .await?;
                        continue;
                    }
                    self.park_core_cancel_cleanup_failure(&fresh, &cleanup_error)
                        .await?;
                }
            }
        }
        Ok(())
    }

    /// P7-5: drain explicit Core cancellation requests (`requested`/`blocked`).
    ///
    /// A cancel that raced past the send/receiver-ready boundary is parked
    /// `NeedsAttention` without any agent call, cleanup, ticket release, or
    /// false confirmation. A provably pre-send cancellation is cancelled on
    /// both roles, owner-scoped tickets are released and verified absent, and
    /// both VMs are observed before the row rolls back and cancellation is
    /// confirmed from that durable observation. Before any cancel/cleanup, both
    /// Core role records are strictly observed through `GetOperationStatus`;
    /// validated post-boundary proof parks the row without destructive action,
    /// and unavailable/invalid observations keep the fail-closed pre-send path.
    /// After a cancel/cleanup failure the roles are re-observed before parking
    /// a cleanup failure. Rows already carrying `core_cleanup_pending` are
    /// owned by [`Self::drain_pending_core_cleanup`].
    async fn drain_pending_core_cancels(&self) -> Result<(), ChvError> {
        let repo = MigrationRepository::new(self.pool.clone());
        let rows = repo
            .list_pending_core_cancels(PENDING_CANCEL_BATCH)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("migration reaper: failed to list pending Core cancellations: {e}"),
            })?;
        if rows.is_empty() {
            return Ok(());
        }

        for pending in rows {
            let record = match repo.get(&pending.migration_id).await {
                Ok(Some(record)) => record,
                Ok(None) => continue,
                Err(e) => {
                    warn!(
                        migration_id = %pending.migration_id,
                        error = %e,
                        "migration reaper: failed to re-read pending Core cancellation row"
                    );
                    continue;
                }
            };
            if record.migration_lane != MigrationLane::Core.as_str() || record.phase == "Completed"
            {
                continue;
            }
            if record.core_cleanup_pending == 1 {
                // Owned by the cleanup retry drain; it confirms cancellation
                // from the same fresh pre-send observation when proof lands.
                continue;
            }
            let fences = match load_core_reaper_fences(&self.pool, &record).await {
                Ok(fences) => fences,
                Err(error) => {
                    self.park_core_cancel_fence_failure(&record, &error.to_string())
                        .await?;
                    continue;
                }
            };
            if core_cancel_boundary_reached(&record) {
                self.park_core_cancel_post_boundary(&record).await?;
                continue;
            }
            // Strictly observe both Core role records before any cancel or
            // cleanup. A validated at/past-send or receiver-ready observation
            // parks immediately without any agent cancel, ticket release, or
            // VM/staging cleanup. Unavailable/invalid observations are not
            // proof and keep the existing fail-closed pre-send path.
            if let Some(proof) = self
                .observe_core_migration_post_boundary(&record, &fences)
                .await
            {
                self.park_core_observed_post_boundary(&record, &proof)
                    .await?;
                continue;
            }
            match self.request_core_cancel_cleanup(&record).await {
                Ok(CoreCleanupAttempt::ObservedPostBoundary {
                    record: fresh,
                    proof,
                }) => {
                    self.park_core_observed_post_boundary(&fresh, &proof)
                        .await?;
                    continue;
                }
                Ok(CoreCleanupAttempt::Completed { observed_at }) => {
                    let fresh = match repo.get(&record.migration_id).await {
                        Ok(Some(fresh)) => fresh,
                        Ok(None) => continue,
                        Err(e) => {
                            warn!(
                                migration_id = %record.migration_id,
                                error = %e,
                                "migration reaper: failed to re-read Core cancellation row after proof"
                            );
                            continue;
                        }
                    };
                    if core_cancel_boundary_reached(&fresh) {
                        self.park_core_cancel_post_boundary(&fresh).await?;
                        continue;
                    }
                    let terminal = matches!(
                        fresh.phase.as_str(),
                        "Failed" | "RolledBack" | "NeedsAttention" | "Completed"
                    );
                    let error_message = format!(
                        "MIGRATION_CANCELLED: Core migration {} cancelled before send after \
                         durable pre-send cleanup proof",
                        fresh.migration_id
                    );
                    if !terminal {
                        let updated = self
                            .finalize_core_pre_send_cleanup_terminal(
                                &fresh,
                                "RolledBack",
                                &error_message,
                                true,
                            )
                            .await?;
                        if !updated {
                            // Another writer may have completed the rollback
                            // concurrently; only confirm if a fresh pre-send
                            // read still carries a cancellable state.
                            if let Ok(Some(recheck)) = repo.get(&fresh.migration_id).await {
                                if !core_cancel_boundary_reached(&recheck)
                                    && matches!(
                                        recheck.core_cancel_state.as_str(),
                                        "requested" | "blocked"
                                    )
                                {
                                    let _ = repo
                                        .confirm_core_cancel_from_observation(
                                            &recheck.migration_id,
                                            &observed_at,
                                        )
                                        .await;
                                }
                            }
                            info!(
                                migration_id = %fresh.migration_id,
                                "migration reaper: Core cancel finalize lost a race; leaving row \
                                 for its owner"
                            );
                            continue;
                        }
                    } else if let Err(e) =
                        repo.clear_core_cleanup_pending(&fresh.migration_id).await
                    {
                        warn!(
                            migration_id = %fresh.migration_id,
                            error = %e,
                            "migration reaper: failed to clear stale Core cleanup marker on \
                             terminal cancel row"
                        );
                    }
                    match repo
                        .confirm_core_cancel_from_observation(&fresh.migration_id, &observed_at)
                        .await
                    {
                        Ok(true) => {}
                        Ok(false) => warn!(
                            migration_id = %fresh.migration_id,
                            "migration reaper: Core cancellation confirmation did not match a \
                             pre-send cancellable row"
                        ),
                        Err(e) => warn!(
                            migration_id = %fresh.migration_id,
                            error = %e,
                            "migration reaper: failed to confirm Core cancellation from observation"
                        ),
                    }
                    if let Err(e) = self
                        .fail_core_operation(
                            &fresh.operation_id,
                            "MIGRATION_CANCELLED",
                            &error_message,
                        )
                        .await
                    {
                        warn!(
                            operation_id = %fresh.operation_id,
                            error = %e,
                            "migration reaper: failed to update Core operation after cancellation"
                        );
                    }
                    info!(
                        migration_id = %fresh.migration_id,
                        "migration reaper: confirmed Core pre-send cancellation from observation"
                    );
                }
                Err(cleanup_error) => {
                    let fresh = match repo.get(&record.migration_id).await {
                        Ok(Some(fresh)) => fresh,
                        Ok(None) => continue,
                        Err(e) => {
                            warn!(
                                migration_id = %record.migration_id,
                                error = %e,
                                "migration reaper: failed to re-read Core cancellation row after failure"
                            );
                            continue;
                        }
                    };
                    if core_cancel_boundary_reached(&fresh) {
                        self.park_core_cancel_post_boundary(&fresh).await?;
                        continue;
                    }
                    // The role may have crossed the boundary after the
                    // pre-check but during/after the cancel RPC. Re-observe
                    // strictly before parking a cleanup failure; only a
                    // validated proof parks post-boundary.
                    if let Some(proof) = self
                        .observe_core_migration_post_boundary_for_fresh(&fresh)
                        .await
                    {
                        self.park_core_observed_post_boundary(&fresh, &proof)
                            .await?;
                        continue;
                    }
                    self.park_core_cancel_cleanup_failure(&fresh, &cleanup_error)
                        .await?;
                }
            }
        }
        Ok(())
    }

    /// Re-read the durable Core row and prove it is the same identity, still
    /// on the Core lane with valid immutable fences, and provably before the
    /// send/receiver-ready boundary. Any race or mismatch aborts all
    /// destructive cleanup.
    async fn revalidate_core_cancel_pre_send(
        &self,
        record: &MigrationRecord,
    ) -> Result<(MigrationRecord, CoreReaperFences), String> {
        let fresh = MigrationRepository::new(self.pool.clone())
            .get(&record.migration_id)
            .await
            .map_err(|e| format!("failed to re-read Core migration before cleanup: {e}"))?
            .ok_or_else(|| "Core migration row disappeared before cleanup".to_string())?;
        if fresh.migration_lane != MigrationLane::Core.as_str()
            || fresh.migration_id != record.migration_id
            || fresh.operation_id != record.operation_id
            || fresh.vm_id != record.vm_id
            || fresh.source_node_id != record.source_node_id
            || fresh.destination_node_id != record.destination_node_id
        {
            return Err(
                "Core migration lane/identity changed before cancellation cleanup".to_string(),
            );
        }
        if core_cancel_boundary_reached(&fresh) {
            return Err(format!(
                "Core migration crossed the send/receiver boundary before cleanup (phase={})",
                fresh.phase
            ));
        }
        let fences = load_core_reaper_fences(&self.pool, &fresh)
            .await
            .map_err(|error| {
                format!("Core migration fences became invalid before cleanup: {error}")
            })?;
        Ok((fresh, fences))
    }

    /// Fail-closed owner-scoped Core pre-send cancellation/cleanup proof:
    /// request both role cancels, release only this operation's prepared
    /// tickets, verify none remain, and observe destination staging/absence
    /// plus a live running source. Returns the fresh destination observation
    /// timestamp (RFC3339) used to confirm cancellation only when the caller's
    /// guarded rollback lands.
    async fn request_core_cancel_cleanup(
        &self,
        record: &MigrationRecord,
    ) -> Result<CoreCleanupAttempt, String> {
        let (fresh, _fences) = self.revalidate_core_cancel_pre_send(record).await?;

        let mut source_client = self
            .connect_core_node(&fresh.source_node_id)
            .await
            .map_err(|e| format!("source node connect failed: {e}"))?;
        let mut dest_client = self
            .connect_core_node(&fresh.destination_node_id)
            .await
            .map_err(|e| format!("destination node connect failed: {e}"))?;

        let (fresh, fences) = self.revalidate_core_cancel_pre_send(record).await?;
        // Re-observe both Core role records after connecting and immediately
        // before any destructive RPC. A validated at/past-boundary proof wins
        // without cancel or cleanup.
        if let Some(proof) = self
            .observe_core_migration_post_boundary(&fresh, &fences)
            .await
        {
            return Ok(CoreCleanupAttempt::ObservedPostBoundary {
                record: Box::new(fresh),
                proof,
            });
        }
        self.cancel_core_role(
            &mut source_client,
            &fresh,
            &fences,
            node_proto::MigrationRole::Source,
        )
        .await
        .map_err(|e| format!("source Core cancel request failed: {e}"))?;
        self.cancel_core_role(
            &mut dest_client,
            &fresh,
            &fences,
            node_proto::MigrationRole::Destination,
        )
        .await
        .map_err(|e| format!("destination Core cancel request failed: {e}"))?;

        // Re-check the durable pre-send boundary before the CP-local ticket
        // release: a concurrent send/receiver marker always wins. Also
        // re-observe both role records so a boundary crossing while the
        // cancellation RPCs were in flight is never mistaken for pre-send.
        let (fresh, fences) = self.revalidate_core_cancel_pre_send(record).await?;
        if let Some(proof) = self
            .observe_core_migration_post_boundary(&fresh, &fences)
            .await
        {
            return Ok(CoreCleanupAttempt::ObservedPostBoundary {
                record: Box::new(fresh),
                proof,
            });
        }
        let handoff_owner = &fences.destination_handoff_owner;

        let lease_repo = chv_controlplane_store::VolumeLeaseRepository::new(self.pool.clone());
        let released = lease_repo
            .release_prepared_handoffs(
                handoff_owner,
                chv_common::now_unix_ms(),
                "core migration cancel pre-send cleanup",
            )
            .await
            .map_err(|e| format!("releasing prepared handoff tickets failed: {e}"))?;
        if released > 0 {
            info!(
                migration_id = %fresh.migration_id,
                released,
                "migration reaper: released Core migration prepared handoff tickets during \
                 cancellation cleanup"
            );
        }
        crate::migration_shared::verify_core_cleanup_handoff_ticket_absence(
            &self.pool,
            handoff_owner,
            &fresh.operation_id,
            &fresh.destination_node_id,
            fences.handoff_epoch,
        )
        .await?;

        let dest_observation = self
            .observe_core_vm(
                &mut dest_client,
                &fresh,
                &fresh.destination_node_id,
                Some((&fresh.migration_id, handoff_owner.as_str())),
            )
            .await
            .map_err(|e| format!("destination Core VM observation failed: {e}"))?;
        let dest_version = validate_destination_core_observation(
            &dest_observation,
            &fresh.operation_id,
            &fresh.destination_node_id,
            &fresh.vm_id,
            &fresh.migration_id,
            chv_common::now_unix_ms(),
        )
        .map_err(|e| format!("destination staging/tombstone observation rejected: {e}"))?;
        let source_observation = self
            .observe_core_vm(&mut source_client, &fresh, &fresh.source_node_id, None)
            .await
            .map_err(|e| format!("source Core VM observation failed: {e}"))?;
        validate_source_core_observation(
            &source_observation,
            &fresh.operation_id,
            &fresh.source_node_id,
            &fresh.vm_id,
            chv_common::now_unix_ms(),
        )
        .map_err(|e| format!("source Core VM observation rejected: {e}"))?;

        let observed_at = observed_ms_to_rfc3339(dest_version.observed_at_ms)
            .map_err(|e| format!("destination Core observation timestamp rejected: {e}"))?;
        Ok(CoreCleanupAttempt::Completed { observed_at })
    }

    /// Guarded terminal transition after a successful pre-send cleanup proof
    /// for a non-terminal Core row. Refuses to land if any post-send boundary
    /// marker appeared or the cancellation state no longer matches the path
    /// that was proven.
    async fn finalize_core_pre_send_cleanup_terminal(
        &self,
        record: &MigrationRecord,
        terminal_phase: &str,
        error_message: &str,
        cancel_requested: bool,
    ) -> Result<bool, ChvError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET phase = ?,
                      error_message = ?,
                      completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      reaper_resume_state = 'blocked',
                      agent_cancel_pending = 0,
                      core_cleanup_pending = 0,
                      core_cleanup_error = NULL
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase IN ('Pending', 'PreflightPassed', 'Prepared', 'Transferring')
                  AND send_invoked_at IS NULL
                  AND destination_receiver_ready_at IS NULL
                  AND cutover_at IS NULL
                  AND destination_activation_observed_at IS NULL
                  AND destination_promoted_at IS NULL
                  AND (
                        (? = 1 AND (
                            cancel_requested_at IS NOT NULL
                            OR core_cancel_state IN ('requested', 'blocked')
                        ))
                     OR (? = 0 AND cancel_requested_at IS NULL
                            AND core_cancel_state NOT IN ('requested', 'blocked'))
                  )"#,
        )
        .bind(terminal_phase)
        .bind(error_message)
        .bind(&record.migration_id)
        .bind(i64::from(cancel_requested))
        .bind(i64::from(cancel_requested))
        .execute(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to finalize Core pre-send cleanup for {}: {e}",
                record.migration_id
            ),
        })?;
        Ok(result.rows_affected() == 1)
    }

    /// Park a failed Core cancellation/cleanup attempt `NeedsAttention` with
    /// `core_cleanup_pending=1` and `core_cancel_state='blocked'`, never
    /// confirming cancellation from an ack or partial cleanup.
    async fn park_core_cancel_cleanup_failure(
        &self,
        record: &MigrationRecord,
        cleanup_error: &str,
    ) -> Result<(), ChvError> {
        let error_message = format!(
            "MIGRATION_CLEANUP_PENDING: Core migration {} pre-send cancellation/cleanup failed: \
             {cleanup_error}; parked NeedsAttention without confirming cancellation",
            record.migration_id
        );
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET phase = 'NeedsAttention',
                      error_message = ?,
                      completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      reaper_resume_state = 'blocked',
                      agent_cancel_pending = 0
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase IN ('Pending', 'PreflightPassed', 'Prepared', 'Transferring')
                  AND send_invoked_at IS NULL
                  AND destination_receiver_ready_at IS NULL
                  AND cutover_at IS NULL
                  AND destination_activation_observed_at IS NULL
                  AND destination_promoted_at IS NULL"#,
        )
        .bind(&error_message)
        .bind(&record.migration_id)
        .execute(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to park Core cancellation cleanup failure for {}: {e}",
                record.migration_id
            ),
        })?;
        let parked_nonterminal = result.rows_affected() == 1;

        let repo = MigrationRepository::new(self.pool.clone());
        let fresh = repo
            .get(&record.migration_id)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "migration reaper: failed to re-read Core cleanup failure row {}: {e}",
                    record.migration_id
                ),
            })?;
        let Some(fresh) = fresh else {
            return Ok(());
        };
        if core_cancel_boundary_reached(&fresh) {
            self.park_core_cancel_post_boundary(&fresh).await?;
            return Ok(());
        }

        if let Err(e) = repo
            .mark_core_cleanup_pending(&fresh.migration_id, cleanup_error)
            .await
        {
            warn!(
                migration_id = %fresh.migration_id,
                error = %e,
                "migration reaper: failed to persist Core cleanup pending marker"
            );
        }
        if let Err(e) = repo.mark_core_cancel_blocked(&fresh.migration_id).await {
            warn!(
                migration_id = %fresh.migration_id,
                error = %e,
                "migration reaper: failed to mark Core cancellation blocked"
            );
        }
        let keep_existing_terminal = matches!(
            fresh.phase.as_str(),
            "Failed" | "RolledBack" | "NeedsAttention"
        );
        if parked_nonterminal || (keep_existing_terminal && fresh.core_cleanup_pending == 1) {
            if let Err(e) = self
                .fail_core_operation(
                    &fresh.operation_id,
                    "MIGRATION_CLEANUP_PENDING",
                    &error_message,
                )
                .await
            {
                warn!(
                    operation_id = %fresh.operation_id,
                    error = %e,
                    "migration reaper: failed to update Core operation after cleanup failure"
                );
            }
        }
        warn!(
            migration_id = %fresh.migration_id,
            cleanup_error = %cleanup_error,
            "migration reaper: Core cancellation/cleanup failed; parked NeedsAttention with \
             core_cleanup_pending and blocked cancel state"
        );
        Ok(())
    }

    /// Park a Core cancellation that reached/raced the send or receiver-ready
    /// boundary. No agent cancel, cleanup, ticket release, rollback, or source
    /// resume is performed; cancellation is never confirmed.
    async fn park_core_cancel_post_boundary(
        &self,
        record: &MigrationRecord,
    ) -> Result<(), ChvError> {
        let repo = MigrationRepository::new(self.pool.clone());
        match repo
            .mark_core_cancel_needs_attention(&record.migration_id)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                if matches!(record.core_cancel_state.as_str(), "requested" | "blocked") {
                    if let Err(e) = repo
                        .set_core_cancel_state(&record.migration_id, "needs_attention")
                        .await
                    {
                        warn!(
                            migration_id = %record.migration_id,
                            error = %e,
                            "migration reaper: failed to persist Core cancel needs-attention state"
                        );
                    }
                }
            }
            Err(e) => warn!(
                migration_id = %record.migration_id,
                error = %e,
                "migration reaper: failed to mark Core cancel needs-attention"
            ),
        }

        let error_message = format!(
            "MIGRATION_CUTOVER_UNKNOWN: Core migration {} cancel requested after durable \
             send/receiver boundary (phase={}, send_invoked={}, receiver_ready={}); no cleanup, \
             rollback, or source resume is permitted",
            record.migration_id,
            record.phase,
            record.send_invoked_at.is_some(),
            record.destination_receiver_ready_at.is_some()
        );
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET phase = 'NeedsAttention',
                      error_message = COALESCE(error_message, ?),
                      completed_at = COALESCE(completed_at, strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      agent_cancel_pending = 0,
                      core_cleanup_pending = 0,
                      core_cleanup_error = NULL
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                  AND (
                        send_invoked_at IS NOT NULL
                     OR destination_receiver_ready_at IS NOT NULL
                     OR cutover_at IS NOT NULL
                     OR destination_activation_observed_at IS NOT NULL
                     OR destination_promoted_at IS NOT NULL
                     OR phase IN ('Cutover', 'Activating')
                  )"#,
        )
        .bind(&error_message)
        .bind(&record.migration_id)
        .execute(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to park post-boundary Core cancellation for {}: {e}",
                record.migration_id
            ),
        })?;
        if result.rows_affected() == 0 {
            info!(
                migration_id = %record.migration_id,
                "migration reaper: Core cancel post-boundary row was already terminal or progressed"
            );
        }
        if let Err(e) = self
            .fail_core_operation(
                &record.operation_id,
                "MIGRATION_CUTOVER_UNKNOWN",
                &error_message,
            )
            .await
        {
            warn!(
                operation_id = %record.operation_id,
                error = %e,
                "migration reaper: failed to update post-boundary Core operation"
            );
        }
        warn!(
            migration_id = %record.migration_id,
            phase = %record.phase,
            "migration reaper: parked Core cancellation after send/receiver boundary without \
             cleanup or confirmation"
        );
        Ok(())
    }

    /// Strictly observe both destination and source Core migration role
    /// records through the migration-aware `GetOperationStatus` path before a
    /// reaper cancel/cleanup. Returns a proof only when at least one validated
    /// observation proves the send/receiver-ready boundary was reached, and
    /// carries only timestamps that the validated observation actually
    /// supplied. Any unavailable/unimplemented/not-found/transport/invalid
    /// observation is logged and never treated as proof.
    async fn observe_core_migration_post_boundary(
        &self,
        record: &MigrationRecord,
        fences: &CoreReaperFences,
    ) -> Option<CoreObservedPostBoundary> {
        let mut combined: Option<CoreObservedPostBoundary> = None;
        for role in [
            node_proto::MigrationRole::Destination,
            node_proto::MigrationRole::Source,
        ] {
            match self.observe_core_migration_role(record, fences, role).await {
                Ok(observation) => {
                    if let Some(proof) =
                        validated_observation_proves_post_boundary(role, &observation)
                    {
                        match combined.as_mut() {
                            Some(existing) => {
                                if existing.send_invoked_at.is_none() {
                                    existing.send_invoked_at = proof.send_invoked_at;
                                }
                                if existing.destination_receiver_ready_at.is_none() {
                                    existing.destination_receiver_ready_at =
                                        proof.destination_receiver_ready_at;
                                }
                                existing.evidence.push_str("; ");
                                existing.evidence.push_str(&proof.evidence);
                            }
                            None => combined = Some(proof),
                        }
                    }
                }
                Err(ChvError::Unimplemented { .. }) => {
                    debug!(
                        migration_id = %record.migration_id,
                        role = ?role,
                        "migration reaper: Core agent does not implement migration-aware role \
                         observation; keeping fail-closed pre-send path"
                    );
                }
                Err(error) => {
                    warn!(
                        migration_id = %record.migration_id,
                        role = ?role,
                        error = %error,
                        "migration reaper: Core migration role observation unavailable or invalid; \
                         not treating it as boundary proof"
                    );
                }
            }
        }
        combined
    }

    /// Re-read the immutable Core fences/global operation generation before
    /// the post-failure race observation. Failure to revalidate is not proof.
    async fn observe_core_migration_post_boundary_for_fresh(
        &self,
        record: &MigrationRecord,
    ) -> Option<CoreObservedPostBoundary> {
        if record.migration_lane != MigrationLane::Core.as_str() || record.phase == "Completed" {
            return None;
        }
        let fences = match load_core_reaper_fences(&self.pool, record).await {
            Ok(fences) => fences,
            Err(error) => {
                warn!(
                    migration_id = %record.migration_id,
                    error = %error,
                    "migration reaper: failed to revalidate Core fences before post-failure role \
                     observation; not treating it as boundary proof"
                );
                return None;
            }
        };
        self.observe_core_migration_post_boundary(record, &fences)
            .await
    }

    /// Observe one persisted Core migration role with a full expectation
    /// bound to the persisted row identity, immutable fences, and global
    /// operation `desired_generation`.
    async fn observe_core_migration_role(
        &self,
        record: &MigrationRecord,
        fences: &CoreReaperFences,
        role: node_proto::MigrationRole,
    ) -> Result<ValidatedMigrationObservation, ChvError> {
        let ids = core_operation_ids(&record.migration_id)?;
        let (node_id, peer_node_id, kind, role_op_id) = match role {
            node_proto::MigrationRole::Source => (
                record.source_node_id.as_str(),
                record.destination_node_id.as_str(),
                node_proto::CoreOperationKind::MigrateVmSource,
                ids.source.as_str(),
            ),
            node_proto::MigrationRole::Destination => (
                record.destination_node_id.as_str(),
                record.source_node_id.as_str(),
                node_proto::CoreOperationKind::MigrateVmDestination,
                ids.destination.as_str(),
            ),
            node_proto::MigrationRole::Unspecified => {
                return Err(ChvError::Precondition {
                    code: "MIGRATION_OBSERVATION_INVALID".to_string(),
                    reason: "Core migration role observation requested with UNSPECIFIED role"
                        .to_string(),
                })
            }
        };
        let mut client = self.connect_core_node(node_id).await.map_err(|reason| {
            ChvError::BackendUnavailable {
                backend: format!("node {node_id}"),
                reason,
            }
        })?;
        let migration_generation = fences.migration_generation;
        let response = tokio::time::timeout(
            self.pending_cancel_timeout,
            client.get_migration_operation_status(
                node_id,
                &record.operation_id,
                kind,
                &record.vm_id,
                migration_generation,
                &record.migration_id,
                role,
                Some("control-plane"),
            ),
        )
        .await
        .map_err(|_| ChvError::BackendUnavailable {
            backend: format!("node {node_id}"),
            reason: format!(
                "Core migration role observation timed out after {}ms",
                self.pending_cancel_timeout.as_millis()
            ),
        })??;
        let expectation = MigrationObservationExpectation {
            node_id,
            operation_id: &record.operation_id,
            kind,
            subject_id: &record.vm_id,
            generation: migration_generation,
            migration_id: &record.migration_id,
            role,
            peer_node_id,
            migration_core_operation_id: role_op_id,
            journal_core_operation_id: role_op_id,
            placement_generation: fences.placement_generation,
            handoff_epoch: fences.handoff_epoch,
        };
        validate_migration_operation_response(&response, &expectation)
    }

    /// Park a Core row after a strictly validated role observation proved it
    /// is at/past the send/receiver-ready boundary. No agent cancel, cleanup,
    /// ticket release, rollback, or source resume is performed. Existing
    /// terminal non-Completed rows are updated; `Completed` is never touched.
    async fn park_core_observed_post_boundary(
        &self,
        record: &MigrationRecord,
        proof: &CoreObservedPostBoundary,
    ) -> Result<bool, ChvError> {
        let error_message = format!(
            "MIGRATION_CUTOVER_UNKNOWN: Core migration {} observed at/past the durable \
             send/receiver boundary through validated Core role observation ({}); no cleanup, \
             rollback, or source resume is permitted",
            record.migration_id, proof.evidence
        );
        let repo = MigrationRepository::new(self.pool.clone());
        let updated = repo
            .record_core_observed_post_boundary(
                &record.migration_id,
                &error_message,
                proof.send_invoked_at.as_deref(),
                proof.destination_receiver_ready_at.as_deref(),
            )
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "migration reaper: failed to record observed post-boundary Core park for {}: {e}",
                    record.migration_id
                ),
            })?;
        if !updated {
            info!(
                migration_id = %record.migration_id,
                "migration reaper: Core observed post-boundary row was Completed or missing; \
                 leaving it untouched"
            );
            return Ok(false);
        }
        if let Err(e) = self
            .fail_core_operation(
                &record.operation_id,
                "MIGRATION_CUTOVER_UNKNOWN",
                &error_message,
            )
            .await
        {
            warn!(
                operation_id = %record.operation_id,
                error = %e,
                "migration reaper: failed to update Core operation after observed post-boundary park"
            );
        }
        warn!(
            migration_id = %record.migration_id,
            phase = %record.phase,
            "migration reaper: parked Core migration NeedsAttention from validated role \
             observation at/past the send/receiver boundary without cleanup or confirmation"
        );
        Ok(true)
    }

    /// Fail closed on a malformed Core fence during cancel/cleanup draining:
    /// no agent call, ticket release, rollback, or confirmation.
    async fn park_core_cancel_fence_failure(
        &self,
        record: &MigrationRecord,
        reason: &str,
    ) -> Result<(), ChvError> {
        let error_message = format!(
            "MIGRATION_PRECONDITION_FAILED: Core migration {} failed fail-closed fence validation \
             during cancel/cleanup drain: {reason}; parked for operator attention without \
             rollback, cleanup, or source resume",
            record.migration_id
        );
        let repo = MigrationRepository::new(self.pool.clone());
        if let Err(e) = repo
            .set_core_cancel_state(&record.migration_id, "needs_attention")
            .await
        {
            warn!(
                migration_id = %record.migration_id,
                error = %e,
                "migration reaper: failed to persist Core cancel state after fence failure"
            );
        }
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET phase = 'NeedsAttention',
                      error_message = ?,
                      completed_at = COALESCE(completed_at, strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      reaper_resume_state = 'blocked',
                      agent_cancel_pending = 0,
                      core_cleanup_pending = 0,
                      core_cleanup_error = NULL
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')"#,
        )
        .bind(&error_message)
        .bind(&record.migration_id)
        .execute(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to park Core fence failure for {}: {e}",
                record.migration_id
            ),
        })?;
        if result.rows_affected() == 0 {
            info!(
                migration_id = %record.migration_id,
                "migration reaper: Core fence failure row was already terminal; cancel state parked"
            );
        }
        if let Err(e) = self
            .fail_core_operation(
                &record.operation_id,
                "MIGRATION_PRECONDITION_FAILED",
                &error_message,
            )
            .await
        {
            warn!(
                operation_id = %record.operation_id,
                error = %e,
                "migration reaper: failed to update Core operation after fence failure"
            );
        }
        warn!(
            migration_id = %record.migration_id,
            reason,
            "migration reaper: parked Core cancellation/cleanup after fence validation failure"
        );
        Ok(())
    }

    /// Rows whose source-VM resume has not reached a final state.
    ///
    /// `stalled_secs` is the *effective* silence, not merely the gap measured
    /// when the reaper failed the row. `fail_migration` overwrites
    /// `updated_at` with the reap time, so `reaper_stalled_secs` freezes the
    /// pre-reap progress gap. If the gate only ever compared that frozen value
    /// against `resume_quiescence_secs()` (which has a `STALE_ROW_SECS`
    /// floor), a reaper configured below the floor — e.g. the 60 s test
    /// timeout — would defer the resume forever even though the sender has
    /// been silent for far longer by then. Adding the time elapsed since the
    /// reap makes the effective silence grow monotonically and lets the retry
    /// pass eventually satisfy the floor.
    async fn pending_resumes(&self) -> Result<Vec<StuckMigrationRow>, ChvError> {
        sqlx::query_as(
            r#"
            SELECT
                m.migration_id,
                m.operation_id,
                m.vm_id,
                m.source_node_id,
                m.destination_node_id,
                m.mode,
                m.phase,
                m.started_at,
                m.updated_at AS last_progress_at,
                m.interrupted_from_phase,
                m.interrupted_at,
                m.reaper_resume_state,
                m.reaper_resume_attempts,
                m.send_invoked_at,
                CAST(
                    (julianday('now') - julianday(m.started_at)) * 86400
                    AS INTEGER
                ) AS started_age_secs,
                COALESCE(m.reaper_stalled_secs, 0)
                    + CAST(
                        (julianday('now') - julianday(m.updated_at)) * 86400
                        AS INTEGER
                    ) AS stalled_secs
            FROM migrations m
            WHERE m.reaper_resume_state IN ('pending', 'resuming')
              -- P7-5: automatic source resume is legacy-lane only. Core rows
              -- (and unknown lanes) never enter the legacy resume pass.
              AND m.migration_lane = 'legacy'
              -- E09 §9.2: after the source `send_migration` dispatch was
              -- released the source may own no VM state. Never auto-resume,
              -- even if a row was queued before the marker was written.
              AND m.send_invoked_at IS NULL
            -- Rotate fairly through the backlog: a deferred row's
            -- `updated_at` is frozen at its reap time, so ordering only by
            -- age would starve every newly reaped migration behind the 64
            -- oldest unresolvable rows forever. Attempts increase once per
            -- drained row, which moves selected rows behind untouched ones.
            ORDER BY m.reaper_resume_attempts ASC, m.updated_at ASC
            LIMIT 64
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("migration reaper: failed to query pending resumes: {e}"),
        })
    }

    /// Claim one pending resume for this pass.
    ///
    /// Returns `true` only when this pass won the claim.
    ///
    /// A `pending` row uses a strict transition (`pending` -> `resuming`).
    /// The old predicate (`state IN ('pending', 'resuming')`) let every pass
    /// claim a row another pass already held, so two passes could both send
    /// `resume_vm` for the same stalled migration. A `resuming` row is
    /// stranded by a CP crash or a failed release write and must still be
    /// reclaimable; its compare-and-swap on `reaper_resume_attempts` gives
    /// that reclaim a single winner while leaving the next tick free to
    /// retry it.
    async fn claim_pending_resume(&self, row: &StuckMigrationRow) -> Result<bool, ChvError> {
        let state = match row.reaper_resume_state.as_deref() {
            Some(state @ ("pending" | "resuming")) => state,
            _ => return Ok(false),
        };

        let result = if state == "pending" {
            sqlx::query(
                "UPDATE migrations SET reaper_resume_state = 'resuming' \
                 WHERE migration_id = ? AND migration_lane = 'legacy' \
                   AND reaper_resume_state = 'pending'",
            )
            .bind(&row.migration_id)
            .execute(&self.pool)
            .await
        } else {
            sqlx::query(
                "UPDATE migrations SET reaper_resume_state = 'resuming', \
                     reaper_resume_attempts = reaper_resume_attempts + 1 \
                 WHERE migration_id = ? AND migration_lane = 'legacy' \
                   AND reaper_resume_state = 'resuming' \
                   AND reaper_resume_attempts = ?",
            )
            .bind(&row.migration_id)
            .bind(row.reaper_resume_attempts)
            .execute(&self.pool)
            .await
        }
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to claim pending resume {}: {e}",
                row.migration_id
            ),
        })?;

        Ok(result.rows_affected() == 1)
    }

    /// Retry every source-VM resume that has not reached a final state.
    ///
    /// A `SkippedSenderActive` refusal is not permanent: the quiescence window
    /// may simply not have elapsed yet. Likewise a source node that is not
    /// heartbeating now may report in a minute. Keeping the intent in the
    /// database (rather than the reaper's loop stack) is what prevents a
    /// transient refusal from stranding the VM paused forever.
    async fn drain_pending_resumes(&self) -> Result<(), ChvError> {
        // Production runs one `run` loop, but the drain is callable directly
        // (tests, a future supervisor). Serialise passes within the process so
        // a second pass cannot observe the first pass's in-flight `resuming`
        // row and mistake it for a crash-stranded one. A crashed pass drops
        // this guard, so the SQL reclaim path above still recovers the row.
        let _drain_guard = drain_pass_lock().lock().await;
        let pending = self.pending_resumes().await?;

        for row in &pending {
            // Claim the row before doing any async work. A late
            // agent-reported `Completed` sets `reaper_resume_state = 'blocked'`
            // concurrently; whichever write wins serialises the decision, and
            // the resume pass will not act on a row it no longer owns.
            match self.claim_pending_resume(row).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    warn!(
                        migration_id = %row.migration_id,
                        error = %e,
                        "migration reaper: failed to claim pending resume"
                    );
                    continue;
                }
            }

            // Attempt accounting: the pending transition leaves the counter
            // alone (so the existing late-`Completed` trigger ordering is
            // unchanged), while the stranded-`resuming` reclaim already
            // incremented it inside its successful CAS. Incrementing twice
            // would also make the CAS token skip a value under contention.
            if row.reaper_resume_state.as_deref() == Some("pending") {
                if let Err(e) = sqlx::query(
                    "UPDATE migrations SET reaper_resume_attempts = reaper_resume_attempts + 1 \
                     WHERE migration_id = ?",
                )
                .bind(&row.migration_id)
                .execute(&self.pool)
                .await
                {
                    warn!(
                        migration_id = %row.migration_id,
                        error = %e,
                        "migration reaper: failed to record resume attempt"
                    );
                }
            }

            let outcome = self.resume_source_vm(row).await;
            let state = match &outcome {
                Ok(ResumeOutcome::Resumed) => {
                    info!(
                        migration_id = %row.migration_id,
                        vm_id = %row.vm_id,
                        source_node_id = %row.source_node_id,
                        "migration reaper: resumed source VM after migration stall"
                    );
                    Some("resumed")
                }
                Ok(ResumeOutcome::SkippedNotTerminal { .. }) => Some("cancelled"),
                Ok(ResumeOutcome::SkippedMissing) => Some("missing"),
                Ok(outcome @ ResumeOutcome::SkippedTerminalRefusal { code }) => {
                    metrics::counter!(
                        "migration_reaper_resume_skipped_total",
                        "reason" => outcome.reason()
                    )
                    .increment(1);
                    warn!(
                        migration_id = %row.migration_id,
                        vm_id = %row.vm_id,
                        source_node_id = %row.source_node_id,
                        refusal_code = %code,
                        "migration reaper: refusing to auto-resume or retry source VM for a terminal migration refusal; operator review required"
                    );
                    Some("blocked")
                }
                Ok(
                    outcome @ (ResumeOutcome::SkippedResumeBlocked
                    | ResumeOutcome::SkippedCoreLane
                    | ResumeOutcome::SkippedUnknownLane),
                ) => {
                    metrics::counter!(
                        "migration_reaper_resume_skipped_total",
                        "reason" => outcome.reason()
                    )
                    .increment(1);
                    warn!(
                        migration_id = %row.migration_id,
                        vm_id = %row.vm_id,
                        source_node_id = %row.source_node_id,
                        "migration reaper: refusing to auto-resume source VM because the row was blocked after it was selected; operator review required"
                    );
                    None
                }
                Ok(outcome @ ResumeOutcome::SkippedPostSend) => {
                    metrics::counter!(
                        "migration_reaper_resume_skipped_total",
                        "reason" => outcome.reason()
                    )
                    .increment(1);
                    warn!(
                        migration_id = %row.migration_id,
                        vm_id = %row.vm_id,
                        source_node_id = %row.source_node_id,
                        "migration reaper: refusing to auto-resume source VM because the source send dispatch was already released (post-cutover ambiguity); operator review required"
                    );
                    Some("blocked")
                }
                Ok(outcome @ ResumeOutcome::SkippedInterruptedAmbiguous { .. }) => {
                    metrics::counter!(
                        "migration_reaper_resume_skipped_total",
                        "reason" => outcome.reason()
                    )
                    .increment(1);
                    warn!(
                        migration_id = %row.migration_id,
                        vm_id = %row.vm_id,
                        source_node_id = %row.source_node_id,
                        interrupted_phase = row.interrupted_from_phase.as_deref().unwrap_or("unknown"),
                        outcome = ?outcome,
                        "migration reaper: refusing to auto-resume source VM for an ambiguous restart-interrupted phase; operator review required"
                    );
                    Some("blocked")
                }
                Ok(ResumeOutcome::SkippedAgentCancelRefused { reason }) => {
                    metrics::counter!(
                        "migration_reaper_resume_skipped_total",
                        "reason" => "agent_cancel_refused"
                    )
                    .increment(1);
                    warn!(
                        migration_id = %row.migration_id,
                        vm_id = %row.vm_id,
                        source_node_id = %row.source_node_id,
                        reason = %reason,
                        "migration reaper: refusing to auto-resume source VM because the agent permanently refused the cancel; operator review required"
                    );
                    Some("blocked")
                }
                Ok(
                    outcome @ (ResumeOutcome::SkippedAgentCancelPending
                    | ResumeOutcome::SkippedCancelSettling { .. }
                    | ResumeOutcome::SkippedSenderActive { .. }
                    | ResumeOutcome::SkippedSourceNodeNotReporting { .. }),
                ) => {
                    metrics::counter!(
                        "migration_reaper_resume_skipped_total",
                        "reason" => outcome.reason()
                    )
                    .increment(1);
                    warn!(
                        migration_id = %row.migration_id,
                        vm_id = %row.vm_id,
                        source_node_id = %row.source_node_id,
                        outcome = ?outcome,
                        "migration reaper: deferring source VM resume (sender liveness not yet proven); retrying next tick"
                    );
                    None
                }
                Err(e) => {
                    warn!(
                        migration_id = %row.migration_id,
                        vm_id = %row.vm_id,
                        source_node_id = %row.source_node_id,
                        error = %e,
                        "migration reaper: failed to resume source VM; will retry next tick"
                    );
                    None
                }
            };

            let final_state = state.unwrap_or("pending");
            match sqlx::query(
                "UPDATE migrations SET reaper_resume_state = ? \
                 WHERE migration_id = ? AND reaper_resume_state = 'resuming'",
            )
            .bind(final_state)
            .bind(&row.migration_id)
            .execute(&self.pool)
            .await
            {
                Ok(result) if result.rows_affected() == 0 => {
                    // Another writer moved the row out of `resuming` (for
                    // example a late agent-reported terminal state) between
                    // our claim and this release. That writer owns the final
                    // state now; log it so a lost release is visible rather
                    // than silently assumed to have landed.
                    warn!(
                        migration_id = %row.migration_id,
                        state = final_state,
                        "migration reaper: resume-state release lost a race (0 rows); another writer owns the row"
                    );
                }
                Ok(_) => {}
                Err(e) => {
                    warn!(
                        migration_id = %row.migration_id,
                        state = final_state,
                        error = %e,
                        "migration reaper: failed to persist resume state"
                    );
                }
            }
        }

        Ok(())
    }

    /// Reap one stalled migration on its persisted lane.
    ///
    /// Returns `false` when the guarded transition did not win (fresh progress
    /// arrived), the row disappeared, or the persisted lane is unknown. Unknown
    /// lanes fail closed with no mutation and are never treated as legacy.
    async fn fail_migration(&self, row: &StuckMigrationRow) -> Result<bool, ChvError> {
        let record = MigrationRepository::new(self.pool.clone())
            .get(&row.migration_id)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "migration reaper: failed to re-read migration {}: {e}",
                    row.migration_id
                ),
            })?;
        let Some(record) = record else {
            return Ok(false);
        };
        let lane = match MigrationLane::from_persisted(&record.migration_lane) {
            Ok(lane) => lane,
            Err(error) => {
                warn!(
                    migration_id = %row.migration_id,
                    lane = %safe_lane_for_log(&record.migration_lane),
                    error = %error,
                    "migration reaper: refusing unknown persisted migration lane; no mutation performed"
                );
                return Ok(false);
            }
        };
        match lane {
            MigrationLane::Legacy => self.fail_legacy_migration(row).await,
            MigrationLane::Core => self.fail_core_migration(row, &record).await,
        }
    }

    /// Mark a single legacy migration as Failed/RolledBack/NeedsAttention with
    /// the historical reaper error message and guarded update.
    async fn fail_legacy_migration(&self, row: &StuckMigrationRow) -> Result<bool, ChvError> {
        let error_msg = format!(
            "operation reaper: migration stalled (no progress for {}s, started {}s ago, threshold={}s, phase={})",
            row.stalled_secs, row.started_age_secs, self.stall_timeout_secs, row.phase
        );

        // E09 §6/§9.2: once the source `send_migration` dispatch was released
        // the source may own no VM state, so the reaper resolves the ambiguity
        // to `NeedsAttention` instead of `Failed`. `NeedsAttention` is
        // terminal, never auto-resumed and never rolled back; the operator
        // follows the runbook. It is also never auto-cancelled at the agents:
        // aborting a live receiver is exactly the destructive action §9.2
        // forbids.
        let post_send = row.send_invoked_at.is_some();
        // E09 §9.1: a shared row reaped before the send marker is a pre-send
        // failure — the failure table's outcome is `RolledBack` (the source
        // still owns the guest), not the legacy `Failed`. The legacy
        // pause-first lane keeps `Failed` so its resume path is unchanged.
        let shared_pre_send = !post_send && row.mode == "shared_storage_memory";
        let terminal_phase = if post_send {
            "NeedsAttention"
        } else if shared_pre_send {
            "RolledBack"
        } else {
            "Failed"
        };

        // A row that restart recovery observed in `MemoryMigration` or
        // `Paused` must not enter the automatic resume queue, even if it moved
        // to one of those phases after the restart marker was written. Fail
        // closed and let an operator decide. The same applies to every shared
        // mode phase and to anything past the send dispatch: those rows cannot
        // prove the source still owns VM state.
        let resume_state = if post_send
            || row.mode == "shared_storage_memory"
            || matches!(
                row.phase.as_str(),
                "Prepared" | "Transferring" | "Cutover" | "Activating"
            )
            || (row.interrupted_at.is_some()
                && matches!(row.phase.as_str(), "MemoryMigration" | "Paused"))
        {
            // Shared-storage mode never pauses the source before the send, so
            // there is nothing for the reaper to resume; a resume could only
            // race a handoff ticket on another node.
            "blocked"
        } else {
            "pending"
        };

        let result = sqlx::query(
            r#"UPDATE migrations
               SET phase = ?,
                   error_message = ?,
                   completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   reaper_resume_state = ?,
                   reaper_stalled_secs = ?,
                   agent_cancel_pending = CASE WHEN ? = 'NeedsAttention' THEN 0 ELSE 1 END
               WHERE migration_id = ?
                 AND migration_lane = 'legacy'
                 AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                 AND updated_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ? || ' seconds')
                 -- The classification above came from the scan snapshot. A
                 -- source send released after that snapshot must not be
                 -- terminalised as `RolledBack`/`Failed`: re-check the marker
                 -- the classification depended on, in the same statement that
                 -- writes the terminal phase.
                 AND (
                       (? = 1 AND send_invoked_at IS NOT NULL)
                    OR (? = 0 AND send_invoked_at IS NULL)
                 )"#,
        )
        .bind(terminal_phase)
        .bind(&error_msg)
        .bind(resume_state)
        .bind(row.stalled_secs)
        .bind(terminal_phase)
        .bind(&row.migration_id)
        .bind(format!("-{}", self.stall_timeout_secs))
        .bind(i64::from(post_send))
        .bind(i64::from(post_send))
        .execute(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to fail migration {}: {e}",
                row.migration_id
            ),
        })?;

        Ok(result.rows_affected() > 0)
    }

    /// P7-5: recover one stalled Core-lane migration without ever falling back
    /// to legacy rollback/resume or treating a gRPC ack alone as durable proof.
    ///
    /// * Pre-send rows (durable CP markers all NULL, and not in `Cutover` /
    ///   `Activating`) are rolled back only after Core cancellation is
    ///   requested on both roles, owner-scoped prepared tickets are released
    ///   and verified absent, and fresh server observations prove the source is
    ///   still running and the destination is absent or a clean staging
    ///   tombstone. Cancellation is confirmed from that real observation
    ///   timestamp. Any cleanup/observation failure parks
    ///   `core_cleanup_pending=1` + `NeedsAttention`, never claims cancel
    ///   confirmation, and never resumes the source.
    /// * Before any pre-send cancel/cleanup, both Core role records are
    ///   strictly observed through `GetOperationStatus` with the persisted
    ///   identity/fences/global generation. A validated at/past-send or
    ///   receiver-ready observation parks `MIGRATION_CUTOVER_UNKNOWN` with no
    ///   cancel, cleanup, ticket release, rollback, or source resume.
    /// * Unavailable, unimplemented, invalid, or identity-mismatched
    ///   observations are never boundary proof; they keep the fail-closed
    ///   pre-send path. After a cancel/cleanup failure the roles are
    ///   re-observed before parking a cleanup failure so a boundary crossing
    ///   during/after the RPC is parked post-boundary instead.
    /// * Post-send / receiver-ready / ambiguous rows are parked
    ///   `NeedsAttention` with `MIGRATION_CUTOVER_UNKNOWN`; no cleanup, ticket
    ///   release, rollback, retry, or source resume is performed.
    /// * A malformed Core fence set fails closed to `NeedsAttention` without
    ///   any destructive cleanup or resume.
    async fn fail_core_migration(
        &self,
        row: &StuckMigrationRow,
        record: &MigrationRecord,
    ) -> Result<bool, ChvError> {
        let fences = match load_core_reaper_fences(&self.pool, record).await {
            Ok(fences) => fences,
            Err(error) => {
                return self
                    .park_core_fence_failure(row, record, &error.to_string())
                    .await;
            }
        };

        if core_post_send_boundary_reached(record) {
            return self.park_core_post_send_needs_attention(row, record).await;
        }

        // Before claiming/attempting any pre-send cleanup, strictly observe
        // both Core role records. A validated at/past-boundary proof parks
        // `MIGRATION_CUTOVER_UNKNOWN` without cancel, ticket release, rollback,
        // or source resume. Unavailable/invalid observations are not proof and
        // keep the existing fail-closed pre-send path.
        if let Some(proof) = self
            .observe_core_migration_post_boundary(record, &fences)
            .await
        {
            return self.park_core_observed_post_boundary(record, &proof).await;
        }

        // Claim the pre-send cleanup with a guarded write before any
        // destructive action. The guarded UPDATE repeats the durable
        // pre-send boundary predicate, so a send/receiver marker or fresh
        // progress written after the scan wins and no cancel/ticket release
        // runs. The claim marker also lets the success/failure transitions
        // prove they still own the row they classified.
        if !self
            .claim_core_pre_send_cleanup(&record.migration_id)
            .await?
        {
            info!(
                migration_id = %record.migration_id,
                "migration reaper: progress/marker arrived before Core pre-send cleanup claim; leaving migration unchanged"
            );
            return Ok(false);
        }

        match self.request_core_pre_send_cleanup(record).await {
            Ok(CoreCleanupAttempt::ObservedPostBoundary {
                record: fresh,
                proof,
            }) => {
                let updated = self
                    .park_core_observed_post_boundary(&fresh, &proof)
                    .await?;
                if !updated {
                    if let Err(release_error) = self
                        .release_core_pre_send_cleanup_claim(&record.migration_id)
                        .await
                    {
                        warn!(
                            migration_id = %record.migration_id,
                            error = %release_error,
                            "migration reaper: failed to release Core cleanup claim after \
                             observed post-boundary park lost"
                        );
                    }
                }
                Ok(updated)
            }
            Ok(CoreCleanupAttempt::Completed { observed_at }) => {
                let error_message = format!(
                    "MIGRATION_STALLED: Core migration stalled before send and was \
                     rolled back after durable pre-send cleanup proof (started {}s ago, \
                     threshold={}s, phase={})",
                    row.started_age_secs, self.stall_timeout_secs, record.phase
                );
                let operation_message = "operation reaper: Core migration stalled before \
                     send; durable pre-send cleanup completed and the migration was rolled \
                     back without resuming the source";
                let updated = self
                    .finalize_core_pre_send_rollback(row, &record.migration_id, &error_message)
                    .await?;
                if !updated {
                    if let Err(release_error) = self
                        .release_core_pre_send_cleanup_claim(&record.migration_id)
                        .await
                    {
                        warn!(
                            migration_id = %record.migration_id,
                            error = %release_error,
                            "migration reaper: failed to release Core cleanup claim after rollback lost"
                        );
                    }
                    info!(
                        migration_id = %record.migration_id,
                        "migration reaper: progress/marker arrived before Core rollback landed; leaving migration unchanged"
                    );
                    return Ok(false);
                }

                let repo = MigrationRepository::new(self.pool.clone());
                if record.core_cancel_state != "confirmed" {
                    match repo
                        .set_core_cancel_state(&record.migration_id, "requested")
                        .await
                    {
                        Ok(true) => match repo
                            .confirm_core_cancel_from_observation(
                                &record.migration_id,
                                &observed_at,
                            )
                            .await
                        {
                            Ok(true) => {}
                            Ok(false) => warn!(
                                migration_id = %record.migration_id,
                                "migration reaper: Core cancel confirmation did not match a pre-send row"
                            ),
                            Err(e) => warn!(
                                migration_id = %record.migration_id,
                                error = %e,
                                "migration reaper: failed to confirm Core cancel from observation"
                            ),
                        },
                        Ok(false) => warn!(
                            migration_id = %record.migration_id,
                            "migration reaper: Core cancel requested state was not applied"
                        ),
                        Err(e) => warn!(
                            migration_id = %record.migration_id,
                            error = %e,
                            "migration reaper: failed to record Core cancel requested state"
                        ),
                    }
                }
                if let Err(e) = self
                    .fail_core_operation(
                        &record.operation_id,
                        "MIGRATION_STALLED",
                        operation_message,
                    )
                    .await
                {
                    warn!(
                        operation_id = %record.operation_id,
                        error = %e,
                        "migration reaper: failed to update Core operation record"
                    );
                }
                info!(
                    migration_id = %record.migration_id,
                    "migration reaper: rolled back stalled Core migration with durable pre-send cleanup proof"
                );
                Ok(true)
            }
            Err(cleanup_error) => {
                // The role may have crossed the boundary during/after the
                // failed cleanup RPCs. Re-read and strictly re-observe before
                // parking a cleanup failure; only validated proof parks
                // post-boundary.
                let repo = MigrationRepository::new(self.pool.clone());
                match repo.get(&record.migration_id).await {
                    Ok(Some(fresh)) => {
                        if let Some(proof) = self
                            .observe_core_migration_post_boundary_for_fresh(&fresh)
                            .await
                        {
                            let updated = self
                                .park_core_observed_post_boundary(&fresh, &proof)
                                .await?;
                            if !updated {
                                if let Err(release_error) = self
                                    .release_core_pre_send_cleanup_claim(&record.migration_id)
                                    .await
                                {
                                    warn!(
                                        migration_id = %record.migration_id,
                                        error = %release_error,
                                        "migration reaper: failed to release Core cleanup claim \
                                         after post-failure observed boundary park lost"
                                    );
                                }
                            }
                            return Ok(updated);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => warn!(
                        migration_id = %record.migration_id,
                        error = %e,
                        "migration reaper: failed to re-read Core cleanup row before post-failure observation"
                    ),
                }
                let error_message = format!(
                    "MIGRATION_STALLED: Core migration stalled before send and pre-send \
                     cleanup failed: {cleanup_error}; parked for operator attention \
                     (started {}s ago, threshold={}s, phase={})",
                    row.started_age_secs, self.stall_timeout_secs, record.phase
                );
                let updated = self
                    .park_core_pre_send_cleanup_failure(
                        row,
                        &record.migration_id,
                        &cleanup_error,
                        &error_message,
                    )
                    .await?;
                if !updated {
                    if let Err(release_error) = self
                        .release_core_pre_send_cleanup_claim(&record.migration_id)
                        .await
                    {
                        warn!(
                            migration_id = %record.migration_id,
                            error = %release_error,
                            "migration reaper: failed to release Core cleanup claim after failure park lost"
                        );
                    }
                    info!(
                        migration_id = %record.migration_id,
                        "migration reaper: progress/marker arrived before Core cleanup-failure park landed; leaving migration unchanged"
                    );
                    return Ok(false);
                }

                let repo = MigrationRepository::new(self.pool.clone());
                if let Err(e) = repo
                    .set_core_cancel_state(&record.migration_id, "needs_attention")
                    .await
                {
                    warn!(
                        migration_id = %record.migration_id,
                        error = %e,
                        "migration reaper: failed to persist Core cancel needs-attention state"
                    );
                }
                if let Err(e) = self
                    .fail_core_operation(&record.operation_id, "MIGRATION_STALLED", &error_message)
                    .await
                {
                    warn!(
                        operation_id = %record.operation_id,
                        error = %e,
                        "migration reaper: failed to update Core operation record"
                    );
                }
                warn!(
                    migration_id = %record.migration_id,
                    cleanup_error = %cleanup_error,
                    "migration reaper: Core pre-send cleanup failed; parked NeedsAttention with core_cleanup_pending"
                );
                Ok(true)
            }
        }
    }

    /// Guarded pre-send cleanup claim. Mirrors the boundary predicate of
    /// `update_core_terminal` and records a deterministic in-progress cleanup
    /// marker owned by this pass. The claim deliberately does not refresh
    /// `updated_at`: freshness remains the durable proof that no progress
    /// arrived, so the later cleanup/finalize guards can still tell a marker
    /// owned by this pass from fresh progress. Any race/fresh progress wins
    /// with no destructive action.
    async fn claim_core_pre_send_cleanup(&self, migration_id: &str) -> Result<bool, ChvError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET core_cleanup_pending = 1,
                      core_cleanup_error = ?
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                  AND updated_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ? || ' seconds')
                  AND send_invoked_at IS NULL
                  AND destination_receiver_ready_at IS NULL
                  AND cutover_at IS NULL
                  AND destination_activation_observed_at IS NULL
                  AND destination_promoted_at IS NULL
                  AND phase IN ('Pending', 'PreflightPassed', 'Prepared', 'Transferring')"#,
        )
        .bind(CORE_CLEANUP_IN_PROGRESS_ERROR)
        .bind(migration_id)
        .bind(format!("-{}", self.stall_timeout_secs))
        .execute(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to claim Core pre-send cleanup for {migration_id}: {e}"
            ),
        })?;
        Ok(result.rows_affected() > 0)
    }

    /// Drop the in-progress claim marker when a concurrent progress report or
    /// boundary marker won. Only this pass's exact marker is cleared, and only
    /// on a still-non-terminal row, so a cleanup failure's durable
    /// `core_cleanup_pending=1` state is never erased.
    async fn release_core_pre_send_cleanup_claim(
        &self,
        migration_id: &str,
    ) -> Result<bool, ChvError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET core_cleanup_pending = 0,
                      core_cleanup_error = NULL
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND core_cleanup_pending = 1
                  AND core_cleanup_error = ?
                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')"#,
        )
        .bind(migration_id)
        .bind(CORE_CLEANUP_IN_PROGRESS_ERROR)
        .execute(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to release Core cleanup claim for {migration_id}: {e}"
            ),
        })?;
        Ok(result.rows_affected() > 0)
    }

    /// True while the row still satisfies the reaper's staleness bound.
    async fn core_row_still_stale(&self, migration_id: &str) -> Result<bool, ChvError> {
        let stale: Option<i64> = sqlx::query_scalar(
            r#"SELECT CASE WHEN updated_at <
                                  strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ? || ' seconds')
                              THEN 1 ELSE 0 END
                 FROM migrations
                WHERE migration_id = ?"#,
        )
        .bind(format!("-{}", self.stall_timeout_secs))
        .bind(migration_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to check Core migration freshness for {migration_id}: {e}"
            ),
        })?;
        Ok(stale == Some(1))
    }

    /// Guarded success transition for a claimed pre-send Core rollback. Clears
    /// the in-progress cleanup marker atomically and refuses to land once any
    /// post-send boundary marker exists.
    async fn finalize_core_pre_send_rollback(
        &self,
        row: &StuckMigrationRow,
        migration_id: &str,
        error_message: &str,
    ) -> Result<bool, ChvError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET phase = 'RolledBack',
                      error_message = ?,
                      completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      reaper_resume_state = 'blocked',
                      reaper_stalled_secs = ?,
                      agent_cancel_pending = 0,
                      core_cleanup_pending = 0,
                      core_cleanup_error = NULL
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                  AND core_cleanup_pending = 1
                  AND core_cleanup_error = ?
                  AND updated_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ? || ' seconds')
                  AND send_invoked_at IS NULL
                  AND destination_receiver_ready_at IS NULL
                  AND cutover_at IS NULL
                  AND destination_activation_observed_at IS NULL
                  AND destination_promoted_at IS NULL
                  AND phase IN ('Pending', 'PreflightPassed', 'Prepared', 'Transferring')"#,
        )
        .bind(error_message)
        .bind(row.stalled_secs)
        .bind(migration_id)
        .bind(CORE_CLEANUP_IN_PROGRESS_ERROR)
        .bind(format!("-{}", self.stall_timeout_secs))
        .execute(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to finalize Core pre-send rollback for {migration_id}: {e}"
            ),
        })?;
        Ok(result.rows_affected() > 0)
    }

    /// Guarded failure transition for a claimed pre-send Core cleanup. Parks
    /// `NeedsAttention` with `core_cleanup_pending=1` and the truthful cleanup
    /// error while still refusing any row that crossed the send boundary.
    async fn park_core_pre_send_cleanup_failure(
        &self,
        row: &StuckMigrationRow,
        migration_id: &str,
        cleanup_error: &str,
        error_message: &str,
    ) -> Result<bool, ChvError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET phase = 'NeedsAttention',
                      error_message = ?,
                      completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      reaper_resume_state = 'blocked',
                      reaper_stalled_secs = ?,
                      agent_cancel_pending = 0,
                      core_cleanup_pending = 1,
                      core_cleanup_error = ?
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                  AND core_cleanup_pending = 1
                  AND core_cleanup_error = ?
                  AND updated_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ? || ' seconds')
                  AND send_invoked_at IS NULL
                  AND destination_receiver_ready_at IS NULL
                  AND cutover_at IS NULL
                  AND destination_activation_observed_at IS NULL
                  AND destination_promoted_at IS NULL
                  AND phase IN ('Pending', 'PreflightPassed', 'Prepared', 'Transferring')"#,
        )
        .bind(error_message)
        .bind(row.stalled_secs)
        .bind(cleanup_error)
        .bind(migration_id)
        .bind(CORE_CLEANUP_IN_PROGRESS_ERROR)
        .bind(format!("-{}", self.stall_timeout_secs))
        .execute(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to park Core pre-send cleanup failure for {migration_id}: {e}"
            ),
        })?;
        Ok(result.rows_affected() > 0)
    }

    /// Guarded terminal transition for a Core-lane row. Keeping the write
    /// guarded on stale progress plus the durable boundary condition ensures a
    /// concurrent progress report or newly-written send/receiver marker wins
    /// over the reaper classification.
    async fn update_core_terminal(
        &self,
        row: &StuckMigrationRow,
        migration_id: &str,
        terminal_phase: &str,
        error_message: &str,
        guard: CoreTerminalGuard,
    ) -> Result<bool, ChvError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET phase = ?,
                      error_message = ?,
                      completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      reaper_resume_state = 'blocked',
                      reaper_stalled_secs = ?,
                      agent_cancel_pending = 0,
                      core_cleanup_pending = 0,
                      core_cleanup_error = NULL
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                  AND updated_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ? || ' seconds')
                  AND (? = 1
                       OR NOT (
                           send_invoked_at IS NULL
                           AND destination_receiver_ready_at IS NULL
                           AND cutover_at IS NULL
                           AND destination_activation_observed_at IS NULL
                           AND destination_promoted_at IS NULL
                           AND phase IN
                               ('Pending', 'PreflightPassed', 'Prepared', 'Transferring')
                       ))"#,
        )
        .bind(terminal_phase)
        .bind(error_message)
        .bind(row.stalled_secs)
        .bind(migration_id)
        .bind(format!("-{}", self.stall_timeout_secs))
        .bind(guard.code())
        .execute(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to transition Core migration {migration_id}: {e}"
            ),
        })?;
        Ok(result.rows_affected() > 0)
    }

    /// Re-read the durable Core row and prove it is still this reaper pass's
    /// stale, claimed, pre-send row with a valid immutable fence set.
    async fn revalidate_claimed_core_pre_send(
        &self,
        record: &MigrationRecord,
    ) -> Result<(MigrationRecord, CoreReaperFences), String> {
        let fresh = MigrationRepository::new(self.pool.clone())
            .get(&record.migration_id)
            .await
            .map_err(|e| format!("failed to re-read Core migration before cleanup: {e}"))?
            .ok_or_else(|| "Core migration row disappeared before cleanup".to_string())?;
        if !matches!(
            MigrationLane::from_persisted(&fresh.migration_lane),
            Ok(MigrationLane::Core)
        ) || fresh.migration_id != record.migration_id
            || fresh.operation_id != record.operation_id
            || fresh.vm_id != record.vm_id
            || fresh.source_node_id != record.source_node_id
            || fresh.destination_node_id != record.destination_node_id
        {
            return Err("Core migration lane/identity changed before cleanup".to_string());
        }
        if fresh.core_cleanup_pending != 1
            || fresh.core_cleanup_error.as_deref() != Some(CORE_CLEANUP_IN_PROGRESS_ERROR)
        {
            return Err(
                "Core migration pre-send cleanup claim was lost before cleanup".to_string(),
            );
        }
        if core_post_send_boundary_reached(&fresh) {
            return Err(format!(
                "Core migration crossed the send/receiver boundary before cleanup (phase={})",
                fresh.phase
            ));
        }
        if !self
            .core_row_still_stale(&fresh.migration_id)
            .await
            .map_err(|e| format!("failed to verify Core migration freshness: {e}"))?
        {
            return Err(
                "Core migration received fresh progress during pre-send cleanup".to_string(),
            );
        }
        let fences = load_core_reaper_fences(&self.pool, &fresh)
            .await
            .map_err(|error| {
                format!("Core migration fences became invalid before cleanup: {error}")
            })?;
        Ok((fresh, fences))
    }

    /// Request both-role Core cancellation, release owner-scoped prepared
    /// tickets, and verify destination/source Core state observations. Any
    /// error is returned as a truthful cleanup-failure reason; no destructive
    /// acknowledgement alone is treated as proof.
    async fn request_core_pre_send_cleanup(
        &self,
        record: &MigrationRecord,
    ) -> Result<CoreCleanupAttempt, String> {
        // Re-check the fresh durable boundary immediately before connecting and
        // again after both connections are established but before any
        // destructive cancel/ticket release.
        let (fresh, _fences) = self.revalidate_claimed_core_pre_send(record).await?;

        let mut source_client = self
            .connect_core_node(&fresh.source_node_id)
            .await
            .map_err(|e| format!("source node connect failed: {e}"))?;
        let mut dest_client = self
            .connect_core_node(&fresh.destination_node_id)
            .await
            .map_err(|e| format!("destination node connect failed: {e}"))?;

        let (fresh, fences) = self.revalidate_claimed_core_pre_send(record).await?;

        // Re-observe both Core role records after connecting and immediately
        // before any destructive RPC. A validated at/past-boundary proof wins
        // without cancel or cleanup.
        if let Some(proof) = self
            .observe_core_migration_post_boundary(&fresh, &fences)
            .await
        {
            return Ok(CoreCleanupAttempt::ObservedPostBoundary {
                record: Box::new(fresh),
                proof,
            });
        }
        self.cancel_core_role(
            &mut source_client,
            &fresh,
            &fences,
            node_proto::MigrationRole::Source,
        )
        .await
        .map_err(|e| format!("source Core cancel request failed: {e}"))?;
        self.cancel_core_role(
            &mut dest_client,
            &fresh,
            &fences,
            node_proto::MigrationRole::Destination,
        )
        .await
        .map_err(|e| format!("destination Core cancel request failed: {e}"))?;

        // Cancellation RPCs can take a bounded but non-trivial time. Re-check
        // the fresh durable pre-send proof immediately before the CP-local
        // destructive ticket release: fresh progress or a send/receiver marker
        // written while the RPCs were in flight wins with no ticket mutation.
        // Role observations are re-validated here as well for boundary proof
        // that has not yet reached the CP row.
        let (fresh, fences) = self.revalidate_claimed_core_pre_send(record).await?;
        if let Some(proof) = self
            .observe_core_migration_post_boundary(&fresh, &fences)
            .await
        {
            return Ok(CoreCleanupAttempt::ObservedPostBoundary {
                record: Box::new(fresh),
                proof,
            });
        }
        let handoff_owner = &fences.destination_handoff_owner;

        let lease_repo = chv_controlplane_store::VolumeLeaseRepository::new(self.pool.clone());
        let released = lease_repo
            .release_prepared_handoffs(
                handoff_owner,
                chv_common::now_unix_ms(),
                "core migration pre-send reaper cleanup",
            )
            .await
            .map_err(|e| format!("releasing prepared handoff tickets failed: {e}"))?;
        if released > 0 {
            info!(
                migration_id = %fresh.migration_id,
                released,
                "migration reaper: released Core migration prepared handoff tickets during pre-send cleanup"
            );
        }
        crate::migration_shared::verify_core_cleanup_handoff_ticket_absence(
            &self.pool,
            handoff_owner,
            &fresh.operation_id,
            &fresh.destination_node_id,
            fences.handoff_epoch,
        )
        .await?;

        let dest_observation = self
            .observe_core_vm(
                &mut dest_client,
                &fresh,
                &fresh.destination_node_id,
                Some((&fresh.migration_id, handoff_owner.as_str())),
            )
            .await
            .map_err(|e| format!("destination Core VM observation failed: {e}"))?;
        let dest_version = validate_destination_core_observation(
            &dest_observation,
            &fresh.operation_id,
            &fresh.destination_node_id,
            &fresh.vm_id,
            &fresh.migration_id,
            chv_common::now_unix_ms(),
        )
        .map_err(|e| format!("destination staging/tombstone observation rejected: {e}"))?;

        let source_observation = self
            .observe_core_vm(&mut source_client, &fresh, &fresh.source_node_id, None)
            .await
            .map_err(|e| format!("source Core VM observation failed: {e}"))?;
        validate_source_core_observation(
            &source_observation,
            &fresh.operation_id,
            &fresh.source_node_id,
            &fresh.vm_id,
            chv_common::now_unix_ms(),
        )
        .map_err(|e| format!("source Core VM observation rejected: {e}"))?;

        let observed_at = observed_ms_to_rfc3339(dest_version.observed_at_ms)
            .map_err(|e| format!("destination Core observation timestamp rejected: {e}"))?;
        Ok(CoreCleanupAttempt::Completed { observed_at })
    }

    /// Bounded connect to a Core node. The outer timeout covers both resolve
    /// and the HTTP/2 handshake so a wedged socket cannot stall the reap loop.
    async fn connect_core_node(&self, node_id: &str) -> Result<NodeClient, String> {
        let node_repo = NodeRepository::new(self.pool.clone());
        let resolved = resolve_node_endpoint(&node_repo, &self.agent_transport, node_id)
            .await
            .map_err(|e| format!("resolve endpoint: {e}"))?;
        match tokio::time::timeout(
            self.pending_cancel_timeout,
            self.node_client_pool.get_or_connect(node_id, &resolved),
        )
        .await
        {
            Ok(Ok(client)) => Ok(client),
            Ok(Err(e)) => Err(format!("connect: {e}")),
            Err(_) => Err(format!(
                "connect timed out after {}ms",
                self.pending_cancel_timeout.as_millis()
            )),
        }
    }

    async fn cancel_core_role(
        &self,
        client: &mut NodeClient,
        record: &MigrationRecord,
        fences: &CoreReaperFences,
        role: node_proto::MigrationRole,
    ) -> Result<(), String> {
        let (node_id, expected_vm_version) = match role {
            node_proto::MigrationRole::Source => (
                record.source_node_id.as_str(),
                fences.source_expected_vm_version,
            ),
            node_proto::MigrationRole::Destination => (
                record.destination_node_id.as_str(),
                fences.destination_expected_vm_version,
            ),
            node_proto::MigrationRole::Unspecified => {
                return Err("cancel role is unspecified".to_string())
            }
        };
        // `CancelMigrationRequest.operation_id` is the original migrate
        // correlation id; the Core cancel operation id is derived by the agent
        // from (migration_id, target_role). The reaper still validates the
        // persisted deterministic cancel ids as part of the immutable fence.
        let response = match tokio::time::timeout(
            self.pending_cancel_timeout,
            client.cancel_migration_core(
                node_id,
                &record.operation_id,
                &record.migration_id,
                &record.vm_id,
                role,
                fences.placement_generation,
                fences.migration_generation,
                fences.handoff_epoch,
                expected_vm_version,
            ),
        )
        .await
        {
            Ok(Ok(response)) => response,
            Ok(Err(e)) => return Err(format!("cancel RPC failed: {e}")),
            Err(_) => {
                return Err(format!(
                    "cancel RPC timed out after {}ms",
                    self.pending_cancel_timeout.as_millis()
                ))
            }
        };
        match (response.cancelled, response.outcome.as_str()) {
            (true, "cancelled") | (false, "not_tracked") => Ok(()),
            (cancelled, outcome) => Err(format!(
                "cancel RPC returned inconsistent/unknown outcome cancelled={cancelled} outcome={outcome:?}"
            )),
        }
    }

    async fn observe_core_vm(
        &self,
        client: &mut NodeClient,
        record: &MigrationRecord,
        node_id: &str,
        staging_scope: Option<(&str, &str)>,
    ) -> Result<node_proto::ObserveVmCoreStateResponse, String> {
        let result = match staging_scope {
            Some((migration_id, destination_operation_id)) => {
                tokio::time::timeout(
                    self.pending_cancel_timeout,
                    client.observe_vm_core_state_for_destination_migration(
                        node_id,
                        &record.vm_id,
                        &record.operation_id,
                        Some("migration_reaper"),
                        migration_id,
                        destination_operation_id,
                    ),
                )
                .await
            }
            None => {
                tokio::time::timeout(
                    self.pending_cancel_timeout,
                    client.observe_vm_core_state(
                        node_id,
                        &record.vm_id,
                        &record.operation_id,
                        Some("migration_reaper"),
                    ),
                )
                .await
            }
        };
        match result {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(e)) => Err(format!("observe RPC failed: {e}")),
            Err(_) => Err(format!(
                "observe RPC timed out after {}ms",
                self.pending_cancel_timeout.as_millis()
            )),
        }
    }

    async fn park_core_fence_failure(
        &self,
        row: &StuckMigrationRow,
        record: &MigrationRecord,
        reason: &str,
    ) -> Result<bool, ChvError> {
        let error_message = format!(
            "MIGRATION_PRECONDITION_FAILED: Core migration row failed fail-closed fence \
             validation: {reason}; parked for operator attention without rollback or source \
             resume (started {}s ago, threshold={}s, phase={})",
            row.started_age_secs, self.stall_timeout_secs, record.phase
        );
        let updated = self
            .update_core_terminal(
                row,
                &record.migration_id,
                "NeedsAttention",
                &error_message,
                CoreTerminalGuard::Any,
            )
            .await?;
        if !updated {
            return Ok(false);
        }
        let repo = MigrationRepository::new(self.pool.clone());
        if let Err(e) = repo
            .set_core_cancel_state(&record.migration_id, "needs_attention")
            .await
        {
            warn!(
                migration_id = %record.migration_id,
                error = %e,
                "migration reaper: failed to persist Core cancel state after fence failure"
            );
        }
        if let Err(e) = self
            .fail_core_operation(
                &record.operation_id,
                "MIGRATION_PRECONDITION_FAILED",
                &error_message,
            )
            .await
        {
            warn!(
                operation_id = %record.operation_id,
                error = %e,
                "migration reaper: failed to update Core operation record"
            );
        }
        warn!(
            migration_id = %record.migration_id,
            reason, "migration reaper: parked Core migration after fence validation failure"
        );
        Ok(true)
    }

    async fn park_core_post_send_needs_attention(
        &self,
        row: &StuckMigrationRow,
        record: &MigrationRecord,
    ) -> Result<bool, ChvError> {
        let error_message = format!(
            "MIGRATION_CUTOVER_UNKNOWN: Core migration reaper observed a stalled migration \
             after the send/receiver boundary (phase={}, send_invoked={}, receiver_ready={}); \
             source resume, rollback, cleanup, and retry are forbidden; operator inspection \
             required (started {}s ago, threshold={}s)",
            record.phase,
            record.send_invoked_at.is_some(),
            record.destination_receiver_ready_at.is_some(),
            row.started_age_secs,
            self.stall_timeout_secs
        );
        let updated = self
            .update_core_terminal(
                row,
                &record.migration_id,
                "NeedsAttention",
                &error_message,
                CoreTerminalGuard::PostSend,
            )
            .await?;
        if !updated {
            info!(
                migration_id = %record.migration_id,
                "migration reaper: progress/boundary changed before Core post-send NeedsAttention park landed; leaving migration unchanged"
            );
            return Ok(false);
        }
        let repo = MigrationRepository::new(self.pool.clone());
        if let Err(e) = repo
            .set_core_cancel_state(&record.migration_id, "needs_attention")
            .await
        {
            warn!(
                migration_id = %record.migration_id,
                error = %e,
                "migration reaper: failed to persist Core post-send cancel state"
            );
        }
        if let Err(e) = self
            .fail_core_operation(
                &record.operation_id,
                "MIGRATION_CUTOVER_UNKNOWN",
                &error_message,
            )
            .await
        {
            warn!(
                operation_id = %record.operation_id,
                error = %e,
                "migration reaper: failed to update Core operation record"
            );
        }
        warn!(
            migration_id = %record.migration_id,
            phase = %record.phase,
            "migration reaper: parked stalled Core migration NeedsAttention after send/receiver boundary"
        );
        Ok(true)
    }

    /// Update a Core operation row to the truthful reaper failure while
    /// preserving the same guarded terminal-status contract as legacy.
    async fn fail_core_operation(
        &self,
        operation_id: &str,
        error_code: &str,
        error_message: &str,
    ) -> Result<(), ChvError> {
        sqlx::query(
            r#"UPDATE operations
                  SET status = 'Failed',
                      error_code = ?,
                      error_message = ?,
                      updated_by = 'migration_reaper',
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                WHERE operation_id = ?
                  AND status NOT IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')"#,
        )
        .bind(error_code)
        .bind(error_message)
        .bind(operation_id)
        .execute(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to update Core operation {operation_id}: {e}"
            ),
        })?;
        Ok(())
    }

    /// Mark the parent operation as Failed so it is no longer considered in-progress.
    async fn fail_operation(
        &self,
        operation_id: &str,
        needs_attention: bool,
    ) -> Result<(), ChvError> {
        let (error_code, error_message) = if needs_attention {
            (
                "MIGRATION_NEEDS_ATTENTION",
                "operation reaper: migration stalled after the source send dispatch was released; \
                 the source must not be resumed (operator review required)",
            )
        } else {
            (
                "MIGRATION_STALLED",
                "operation reaper: migration stalled (no progress within timeout)",
            )
        };
        sqlx::query(
            r#"UPDATE operations
               SET status = 'Failed',
                   error_code = ?,
                   error_message = ?,
                   updated_by = 'migration_reaper',
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
               WHERE operation_id = ?
                 AND status NOT IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')"#,
        )
        .bind(error_code)
        .bind(error_message)
        .bind(operation_id)
        .execute(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "migration reaper: failed to fail operation {}: {e}",
                operation_id
            ),
        })?;

        Ok(())
    }

    /// Resume the source VM after a stall, but only when sender liveness is
    /// positively excluded.
    ///
    /// Best-effort `CancelMigration` is not enough on its own: the agent may be
    /// unreachable, or the RPC may still be in flight. Instead of unpausing
    /// underneath a possibly-live stream we require all of:
    ///
    /// 1. the migration row is terminal (`Failed`/`RolledBack`) — a raced
    ///    progress report that moved the phase wins and blocks the resume;
    /// 2. the durable `agent_cancel_pending` flag has been cleared, i.e. both
    ///    participating agents confirmed the cancel (or reported no task), and
    ///    no permanent refusal was parked in `agent_cancel_last_error`;
    /// 3. no progress has been observed for at least the stall timeout (and
    ///    never less than `STALE_ROW_SECS`);
    /// 4. the source node is still sending node heartbeats, i.e. the agent is
    ///    alive and reachable but is not reporting migration progress.
    ///
    /// If the source node is unreachable we cannot prove the migration task is
    /// dead, so the source stays paused and an operator must intervene. This is
    /// the fail-safe direction: a paused VM is recoverable; an unpause racing a
    /// live memory sender is not.
    async fn resume_source_vm(&self, row: &StuckMigrationRow) -> Result<ResumeOutcome, ChvError> {
        // 1. Confirm the reaper's transition actually won (or the migration was
        // already rolled back). Never resume a Completed migration: VM state
        // lives on the destination in that case.
        let state: Option<ResumeGateRow> = sqlx::query_as(
            "SELECT m.phase, m.agent_cancel_pending, m.agent_cancel_last_error, \
                        m.reaper_resume_state, m.send_invoked_at, \
                        CAST((julianday('now') - julianday(m.agent_cancel_confirmed_at)) * 86400 \
                             AS INTEGER), \
                        m.migration_lane, o.error_code \
                 FROM migrations m \
                 LEFT JOIN operations o ON o.operation_id = m.operation_id \
                 WHERE m.migration_id = ?",
        )
        .bind(&row.migration_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "reaper: failed to re-check phase for migration {}: {e}",
                row.migration_id
            ),
        })?;
        let (
            phase,
            agent_cancel_pending,
            agent_cancel_last_error,
            resume_state,
            send_invoked_at,
            cancel_settle_secs,
            persisted_lane,
            operation_error_code,
        ) = match state {
            Some(state) => state,
            None => return Ok(ResumeOutcome::SkippedMissing),
        };
        if let Some(code) = operation_error_code
            .as_deref()
            .filter(|code| crate::migration::is_terminal_migration_refusal(code))
        {
            return Ok(ResumeOutcome::SkippedTerminalRefusal {
                code: code.to_string(),
            });
        }
        // P7-5: the legacy resume path is only for the explicit legacy lane.
        // A Core row (or an unknown lane) can never call legacy `resume_vm`.
        match MigrationLane::from_persisted(&persisted_lane) {
            Ok(MigrationLane::Legacy) => {}
            Ok(MigrationLane::Core) => return Ok(ResumeOutcome::SkippedCoreLane),
            Err(error) => {
                warn!(
                    migration_id = %row.migration_id,
                    lane = %safe_lane_for_log(&persisted_lane),
                    error = %error,
                    "migration reaper: refusing legacy resume for unknown persisted migration lane"
                );
                return Ok(ResumeOutcome::SkippedUnknownLane);
            }
        }
        // E09 §9.2: the durable pre-dispatch marker may have landed after this
        // row was selected. Once the source send dispatch was released, the
        // source may own no VM state: never resume, never roll back.
        if send_invoked_at.is_some() {
            return Ok(ResumeOutcome::SkippedPostSend);
        }
        // A late agent-reported `Completed` (or another safety rule) may have
        // blocked this row after the resume snapshot was taken. Never resume
        // underneath that decision. `pending` and `resuming` are the states
        // this pass owns; a NULL state is left to the caller's explicit
        // eligibility check.
        if matches!(
            resume_state.as_deref(),
            Some(state) if state != "pending" && state != "resuming"
        ) {
            return Ok(ResumeOutcome::SkippedResumeBlocked);
        }
        match phase.as_str() {
            "Failed" | "RolledBack" => {}
            other => {
                return Ok(ResumeOutcome::SkippedNotTerminal {
                    phase: other.to_string(),
                });
            }
        }

        // 2. Cancel before resume. A detached agent task may still be alive
        // even though its control-plane owner is gone; unpausing the source
        // underneath it would race a live sender. The drain runs before the
        // reap on every tick, so a newly failed row resumes on the next tick
        // at the earliest.
        if agent_cancel_pending != 0 {
            return Ok(ResumeOutcome::SkippedAgentCancelPending);
        }
        // Let the confirmed cancel settle for at least one report interval.
        // The agent may still have a terminal progress report in its pending
        // queue; resuming in the same tick would race it, and a late
        // `Completed` would have blocked the resume.
        if let Some(age) = cancel_settle_secs {
            if age < AGENT_CANCEL_SETTLE_SECS {
                return Ok(ResumeOutcome::SkippedCancelSettling {
                    age_secs: age,
                    required_secs: AGENT_CANCEL_SETTLE_SECS,
                });
            }
        }
        // A permanent refusal clears the pending flag (so the drain stops
        // retrying) but it is *not* a confirmation. The agent may still be
        // running a detached task, so never auto-resume; an operator must
        // inspect the node/VM (docs/OPERATIONS.md).
        if let Some(reason) = agent_cancel_last_error {
            return Ok(ResumeOutcome::SkippedAgentCancelRefused { reason });
        }

        // Restart recovery cannot prove an agent-side task stopped. If it
        // observed an ambiguous phase (`MemoryMigration` speaks for itself;
        // `Paused` may own the only live VM state), never auto-resume even
        // when the reaper's normal silence gate is satisfied. `interrupted_at`
        // is set both for terminalized rows and for rows recovery could only
        // observe; `interrupted_from_phase` preserves the phase.
        if row.interrupted_at.is_some() {
            let interrupted_phase = row
                .interrupted_from_phase
                .as_deref()
                .unwrap_or(row.phase.as_str());
            if matches!(interrupted_phase, "MemoryMigration" | "Paused") {
                return Ok(ResumeOutcome::SkippedInterruptedAmbiguous {
                    phase: interrupted_phase.to_string(),
                });
            }
        }

        // 3. The candidate's pre-failure progress age is the authoritative
        // "sender has been silent for" duration: `fail_migration` just wrote
        // `updated_at = now`, so re-reading that column here would erase the
        // very evidence we need.
        let required_quiescence_secs = self.resume_quiescence_secs();
        if row.stalled_secs < required_quiescence_secs {
            return Ok(ResumeOutcome::SkippedSenderActive {
                last_progress_age_secs: row.stalled_secs,
                required_secs: required_quiescence_secs,
            });
        }

        // 4. Positive evidence that the agent is alive. A stale heartbeat means
        // we cannot tell whether a sender is still running, so refuse.
        let heartbeat_age_secs = self
            .source_node_heartbeat_age_secs(&row.source_node_id)
            .await?;
        match heartbeat_age_secs {
            Some(age) if age <= SOURCE_NODE_HEARTBEAT_MAX_AGE_SECS => {}
            other => {
                return Ok(ResumeOutcome::SkippedSourceNodeNotReporting {
                    heartbeat_age_secs: other,
                });
            }
        }

        // Fetch the current VM generation from the desired state store.
        let generation: Option<(Option<i64>,)> =
            sqlx::query_as("SELECT desired_generation FROM vm_desired_state WHERE vm_id = ?")
                .bind(&row.vm_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!(
                        "reaper: failed to fetch generation for VM {}: {e}",
                        row.vm_id
                    ),
                })?;
        let generation = match generation {
            Some((Some(g),)) => g.to_string(),
            _ => "1".to_string(),
        };

        let node_repo = NodeRepository::new(self.pool.clone());
        let resolved =
            resolve_node_endpoint(&node_repo, &self.agent_transport, &row.source_node_id).await?;
        let mut client = self
            .node_client_pool
            .get_or_connect(&row.source_node_id, &resolved)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "reaper: failed to connect to source node {}: {e}",
                    row.source_node_id
                ),
            })?;

        let op_id = format!("reaper-resume-{}", row.migration_id);
        client
            .resume_vm(
                &row.source_node_id,
                &row.vm_id,
                &generation,
                &op_id,
                Some("migration_reaper"),
            )
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "reaper: resume_vm failed for vm={} node={}: {e}",
                    row.vm_id, row.source_node_id
                ),
            })?;

        Ok(ResumeOutcome::Resumed)
    }

    /// Minimum no-progress window before a resume is allowed. The configured
    /// stall timeout wins when larger; `STALE_ROW_SECS` is the floor because a
    /// shorter window cannot distinguish silence from a healthy delayed report.
    fn resume_quiescence_secs(&self) -> i64 {
        self.stall_timeout_secs.max(STALE_ROW_SECS)
    }

    /// Age of the source node's last heartbeat. `None` means the node has no
    /// observed-state row (never reported) or its heartbeat is future-dated
    /// (clock moved backwards / writer clock ahead); both are treated as
    /// unreachable, never as fresh.
    async fn source_node_heartbeat_age_secs(&self, node_id: &str) -> Result<Option<i64>, ChvError> {
        let last_seen: Option<(Option<String>,)> =
            sqlx::query_as("SELECT last_seen_at FROM node_observed_state WHERE node_id = ?")
                .bind(node_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("reaper: failed to query source node heartbeat: {e}"),
                })?;

        let Some((Some(last_seen),)) = last_seen else {
            return Ok(None);
        };
        let parsed =
            chv_common::datetime::parse_rfc3339(&last_seen).map_err(|e| ChvError::Internal {
                reason: format!(
                    "reaper: failed to parse source node last_seen_at '{last_seen}': {e}"
                ),
            })?;
        let age_secs = (time::OffsetDateTime::now_utc() - parsed).whole_seconds();
        if age_secs < 0 {
            // A future timestamp means the clock moved backwards (or the
            // heartbeat writer's clock is ahead). It is not positive evidence
            // that the agent is alive, and treating it as fresh would let the
            // reaper resume a source VM underneath a possibly-live sender.
            warn!(
                node_id,
                last_seen_at = %last_seen,
                age_secs,
                "reaper: source node heartbeat is in the future; refusing to treat it as live"
            );
            return Ok(None);
        }
        Ok(Some(age_secs))
    }
}

/// Deterministic in-progress marker owned by one reaper cleanup pass. A
/// claimed row must still carry it for the success/failure transition to land.
const CORE_CLEANUP_IN_PROGRESS_ERROR: &str = "core pre-send cleanup in progress";

/// Validated Core-role observation evidence proving the migration is at or
/// past the durable send/receiver-ready boundary. Timestamps are carried only
/// when the validated observation actually supplied them; missing markers are
/// never fabricated.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CoreObservedPostBoundary {
    send_invoked_at: Option<String>,
    destination_receiver_ready_at: Option<String>,
    evidence: String,
}

/// Outcome of an attempted pre-send Core cancel/cleanup. A validated role
/// observation may prove the boundary was crossed before any destructive RPC
/// (or after the cancel RPCs but before ticket release); that outcome must
/// park post-boundary rather than be mistaken for a cleanup failure.
enum CoreCleanupAttempt {
    Completed {
        observed_at: String,
    },
    ObservedPostBoundary {
        record: Box<MigrationRecord>,
        proof: CoreObservedPostBoundary,
    },
}

/// Classify one strictly validated Core migration observation as boundary
/// proof. Mirrors the agent/store pre-send boundary classification, extended
/// with the durable destination receiver-ready markers from the protocol.
fn validated_observation_proves_post_boundary(
    role: node_proto::MigrationRole,
    observation: &ValidatedMigrationObservation,
) -> Option<CoreObservedPostBoundary> {
    use cellhv_core_types::MigrationPhase;

    let observed = &observation.observation;
    let progressed_phase = matches!(
        observation.local_phase,
        MigrationPhase::Transferring
            | MigrationPhase::CutoverObserved
            | MigrationPhase::Activated
            | MigrationPhase::Completed
    );
    let mut markers: Vec<&'static str> = Vec::new();
    let role_name = match role {
        node_proto::MigrationRole::Destination => {
            for (name, value) in [
                ("receiver_ready_at", observed.receiver_ready_at.as_str()),
                ("receive_started_at", observed.receive_started_at.as_str()),
                (
                    "receive_completed_at",
                    observed.receive_completed_at.as_str(),
                ),
                ("cutover_observed_at", observed.cutover_observed_at.as_str()),
                (
                    "activation_observed_at",
                    observed.activation_observed_at.as_str(),
                ),
                ("activated_at", observed.activated_at.as_str()),
            ] {
                if !value.is_empty() {
                    markers.push(name);
                }
            }
            "destination"
        }
        node_proto::MigrationRole::Source => {
            // Source records carry only source-role markers. Destination
            // receiver/activation markers on a source observation are not
            // proof; source proof is its send marker, cutover observation, or
            // a progressed local phase.
            for (name, value) in [
                ("send_invoked_at", observed.send_invoked_at.as_str()),
                ("cutover_observed_at", observed.cutover_observed_at.as_str()),
            ] {
                if !value.is_empty() {
                    markers.push(name);
                }
            }
            "source"
        }
        node_proto::MigrationRole::Unspecified => return None,
    };
    if progressed_phase {
        markers.push("progressed_local_phase");
    }
    if markers.is_empty() {
        return None;
    }
    Some(CoreObservedPostBoundary {
        send_invoked_at: (role == node_proto::MigrationRole::Source
            && !observed.send_invoked_at.is_empty())
        .then(|| observed.send_invoked_at.clone()),
        destination_receiver_ready_at: (role == node_proto::MigrationRole::Destination
            && !observed.receiver_ready_at.is_empty())
        .then(|| observed.receiver_ready_at.clone()),
        evidence: format!(
            "{role_name} observation markers=[{}] local_phase={}",
            markers.join(","),
            observed.local_phase
        ),
    })
}

/// Persisted Core fences validated before any reaper action.
struct CoreReaperFences {
    source_expected_vm_version: u64,
    destination_expected_vm_version: u64,
    placement_generation: u64,
    /// Global lifecycle generation of the migration operation
    /// (`operations.desired_generation`). Carried as cancel metadata
    /// `desired_state_version`; never substituted with the placement fence.
    migration_generation: u64,
    handoff_epoch: u64,
    destination_handoff_owner: String,
}

/// Which durable boundary condition the guarded Core terminal UPDATE must
/// still observe. `Any` is only used for fail-closed park on a malformed row
/// where no destructive action is performed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoreTerminalGuard {
    PostSend,
    Any,
}

impl CoreTerminalGuard {
    const fn code(self) -> i64 {
        match self {
            Self::PostSend => 0,
            Self::Any => 1,
        }
    }
}

/// True once a Core row has crossed the send/receiver-ready boundary, or is
/// in a phase that can only follow that boundary. In contrast to
/// [`core_post_send_boundary_reached`], terminal pre-send rows
/// (`Failed`/`RolledBack`/`NeedsAttention`) remain eligible for pre-send
/// cancellation cleanup confirmation when every boundary marker is still NULL.
fn core_cancel_boundary_reached(record: &MigrationRecord) -> bool {
    record.send_invoked_at.is_some()
        || record.destination_receiver_ready_at.is_some()
        || record.cutover_at.is_some()
        || record.destination_activation_observed_at.is_some()
        || record.destination_promoted_at.is_some()
        || matches!(
            record.phase.as_str(),
            "Cutover" | "Activating" | "Completed"
        )
}

/// True once any durable post-send boundary proof exists on the fresh row.
/// `Cutover`/`Activating` are fail-closed post-send even if a marker is
/// somehow missing; any unexpected non-terminal phase is also treated as
/// post-send rather than as rollback-safe.
pub(crate) fn core_post_send_boundary_reached(record: &MigrationRecord) -> bool {
    record.core_post_send_boundary_reached()
}

/// Validate the immutable Core fence/identity set persisted on a `core` row
/// before using it for cancellation or pre-send proof. Missing, malformed, or
/// mismatched fences fail closed.
fn validate_core_reaper_fences(record: &MigrationRecord) -> Result<CoreReaperFences, ChvError> {
    let invalid = |reason: String| ChvError::Precondition {
        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
        reason,
    };
    if record.migration_lane != MigrationLane::Core.as_str() {
        return Err(invalid(format!(
            "expected Core lane, found {:?}",
            safe_lane_for_log(&record.migration_lane)
        )));
    }
    if record.mode != "shared_storage_memory" {
        return Err(invalid(format!(
            "Core migration {} has unsupported mode {:?}",
            record.migration_id, record.mode
        )));
    }
    for (field, value) in [
        ("migration_id", record.migration_id.as_str()),
        ("operation_id", record.operation_id.as_str()),
        ("vm_id", record.vm_id.as_str()),
        ("source_node_id", record.source_node_id.as_str()),
        ("destination_node_id", record.destination_node_id.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(invalid(format!(
                "Core migration {} has empty {field}",
                record.migration_id
            )));
        }
    }
    if record.source_node_id == record.destination_node_id {
        return Err(invalid(format!(
            "Core migration {} has identical source/destination node",
            record.migration_id
        )));
    }
    let positive = |value: Option<i64>, field: &str| -> Result<u64, ChvError> {
        match value {
            Some(value) if value > 0 => Ok(value as u64),
            _ => Err(invalid(format!(
                "Core migration {} has missing/non-positive {field}",
                record.migration_id
            ))),
        }
    };
    let source_expected_vm_version = positive(
        record.source_expected_vm_version,
        "source_expected_vm_version",
    )?;
    let destination_expected_vm_version = positive(
        record.destination_expected_vm_version,
        "destination_expected_vm_version",
    )?;
    let placement_generation = positive(
        record.core_placement_generation,
        "core_placement_generation",
    )?;
    let handoff_epoch = positive(record.core_handoff_epoch, "core_handoff_epoch")?;
    for (field, value) in [
        ("source_observed_at_ms", record.source_observed_at_ms),
        (
            "destination_observed_at_ms",
            record.destination_observed_at_ms,
        ),
    ] {
        if !matches!(value, Some(v) if v > 0) {
            return Err(invalid(format!(
                "Core migration {} has missing/non-positive {field}",
                record.migration_id
            )));
        }
    }
    let ids = core_operation_ids(&record.migration_id).map_err(|error| {
        invalid(format!(
            "Core migration {} cannot derive deterministic Core operation ids: {error}",
            record.migration_id
        ))
    })?;
    for (field, got, expected) in [
        (
            "source_core_operation_id",
            record.source_core_operation_id.as_deref(),
            ids.source.as_str(),
        ),
        (
            "destination_core_operation_id",
            record.destination_core_operation_id.as_deref(),
            ids.destination.as_str(),
        ),
        (
            "cancel_source_core_operation_id",
            record.cancel_source_core_operation_id.as_deref(),
            ids.cancel_source.as_str(),
        ),
        (
            "cancel_destination_core_operation_id",
            record.cancel_destination_core_operation_id.as_deref(),
            ids.cancel_destination.as_str(),
        ),
    ] {
        if got != Some(expected) {
            return Err(invalid(format!(
                "Core migration {} persisted {field} mismatch",
                record.migration_id
            )));
        }
    }
    Ok(CoreReaperFences {
        source_expected_vm_version,
        destination_expected_vm_version,
        placement_generation,
        migration_generation: 0,
        handoff_epoch,
        destination_handoff_owner: ids.destination,
    })
}

/// Validate the persisted Core fences and load the migration operation's
/// positive global `desired_generation` from the control-plane journal.
///
/// Cancel requests must stamp this global generation as
/// `meta.desired_state_version` so the agent's monotonic lifecycle fence
/// accepts them after a migration dispatched at the same generation. The
/// placement generation stays placement-only. Missing/non-positive journal
/// state fails closed before any cancellation RPC.
async fn load_core_reaper_fences(
    pool: &StorePool,
    record: &MigrationRecord,
) -> Result<CoreReaperFences, ChvError> {
    let mut fences = validate_core_reaper_fences(record)?;
    let invalid = |reason: String| ChvError::Precondition {
        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
        reason,
    };
    let raw: Option<i64> =
        sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
            .bind(&record.operation_id)
            .fetch_optional(pool)
            .await
            .map_err(|error| ChvError::Internal {
                reason: format!(
                    "failed to read desired_generation for Core migration operation {}: {error}",
                    record.operation_id
                ),
            })?
            .flatten();
    fences.migration_generation = raw
        .and_then(|generation| u64::try_from(generation).ok())
        .filter(|generation| *generation > 0)
        .ok_or_else(|| {
            invalid(format!(
                "Core migration {} operation {} has missing/non-positive global desired_generation",
                record.migration_id, record.operation_id
            ))
        })?;
    Ok(fences)
}

fn observed_ms_to_rfc3339(observed_at_ms: i64) -> Result<String, String> {
    let nanos = i128::from(observed_at_ms)
        .checked_mul(1_000_000)
        .ok_or_else(|| format!("timestamp {observed_at_ms} overflows nanoseconds"))?;
    let timestamp = time::OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .map_err(|error| format!("timestamp {observed_at_ms} is invalid: {error}"))?;
    let text = chv_common::datetime::format_rfc3339(timestamp);
    if text.trim().is_empty() {
        Err(format!("timestamp {observed_at_ms} formatted empty"))
    } else {
        Ok(text)
    }
}

/// Render an unexpected persisted lane safely for logs: bounded and escaped
/// so an unknown/corrupt value can never inject log lines.
fn safe_lane_for_log(raw: &str) -> String {
    const MAX_CHARS: usize = 64;
    let mut out = String::new();
    for (index, ch) in raw.chars().enumerate() {
        if index >= MAX_CHARS {
            out.push_str("...");
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            out.push(ch);
        } else {
            for escaped in ch.escape_default() {
                out.push(escaped);
            }
        }
    }
    if out.is_empty() {
        out.push_str("<empty>");
    }
    out
}

/// Result of signalling one agent endpoint.
enum NodeCancelOutcome {
    /// The agent answered (task aborted, or no task was tracked).
    Confirmed { cancelled: bool, outcome: String },
    /// The agent could not be reached or failed transiently.
    Retry { reason: &'static str },
    /// The agent can never honour this cancel; retrying is pointless.
    Permanent { reason: String },
}

/// Why a source VM was (or was not) resumed after a reap.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ResumeOutcome {
    Resumed,
    /// The migration was no longer terminal by the time we looked — a progress
    /// report raced the reap. Do not touch the VM.
    SkippedNotTerminal {
        phase: String,
    },
    /// A detached agent task may still exist; the durable cancel has not been
    /// confirmed yet.
    SkippedAgentCancelPending,
    /// The cancel is confirmed but has not settled long enough for the agent's
    /// queued terminal report to arrive.
    SkippedCancelSettling {
        age_secs: i64,
        required_secs: i64,
    },
    /// The agent permanently refused the cancel, so confirmation is
    /// impossible. The task may still exist; block for operator review.
    SkippedAgentCancelRefused {
        reason: String,
    },
    /// The sender has not been silent long enough to prove it is gone.
    SkippedSenderActive {
        last_progress_age_secs: i64,
        required_secs: i64,
    },
    /// The source node is not heartbeating, so agent-task liveness cannot be
    /// established. The VM stays paused for operator review.
    SkippedSourceNodeNotReporting {
        heartbeat_age_secs: Option<i64>,
    },
    /// E09 §9.2: the source `send_migration` dispatch was released, so the
    /// source may own no VM state. Never auto-resume.
    SkippedPostSend,
    /// A restart observed this migration in `MemoryMigration` or `Paused`.
    /// Recovery cannot prove the agent-side task stopped, so automatic resume
    /// is blocked permanently for operator review.
    SkippedInterruptedAmbiguous {
        phase: String,
    },
    /// A late agent-reported `Completed` (or another safety rule) marked the
    /// row blocked after this resume attempt was selected; leave it blocked.
    SkippedResumeBlocked,
    /// The migration row disappeared between the scan and the resume.
    SkippedMissing,
    /// P7-5: the row is on the Core lane; legacy source resume is forbidden.
    SkippedCoreLane,
    /// P7-5: the persisted lane is unknown; fail closed and never resume.
    SkippedUnknownLane,
    /// ADR-056 §5: a deterministic terminal preflight refusal (including the
    /// MIGRATION_TLS_* codes) must never be auto-resumed/retried.
    SkippedTerminalRefusal {
        code: String,
    },
}

/// Gate inputs re-read at resume time: `(phase, agent_cancel_pending,
/// agent_cancel_last_error, reaper_resume_state, send_invoked_at, seconds since
/// the cancel was confirmed, migration_lane, operation_error_code)`.
type ResumeGateRow = (
    String,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    String,
    Option<String>,
);

impl ResumeOutcome {
    fn reason(&self) -> &'static str {
        match self {
            Self::Resumed => "resumed",
            Self::SkippedNotTerminal { .. } => "not_terminal",
            Self::SkippedAgentCancelPending => "agent_cancel_pending",
            Self::SkippedCancelSettling { .. } => "agent_cancel_settling",
            Self::SkippedAgentCancelRefused { .. } => "agent_cancel_refused",
            Self::SkippedSenderActive { .. } => "sender_active",
            Self::SkippedSourceNodeNotReporting { .. } => "source_node_not_reporting",
            Self::SkippedPostSend => "post_send",
            Self::SkippedInterruptedAmbiguous { .. } => "interrupted_ambiguous",
            Self::SkippedResumeBlocked => "resume_blocked",
            Self::SkippedMissing => "missing",
            Self::SkippedCoreLane => "core_lane",
            Self::SkippedUnknownLane => "unknown_lane",
            Self::SkippedTerminalRefusal { .. } => "terminal_refusal",
        }
    }
}

#[derive(sqlx::FromRow)]
struct StuckMigrationRow {
    migration_id: String,
    operation_id: String,
    vm_id: String,
    source_node_id: String,
    destination_node_id: String,
    /// E09: the durable data path. Only shared rows own prepared handoff
    /// tickets that a pre-send reap must release.
    mode: String,
    phase: String,
    started_at: String,
    last_progress_at: String,
    interrupted_from_phase: Option<String>,
    interrupted_at: Option<String>,
    /// Durable resume state as observed by the scan (`pending` or
    /// `resuming` for rows from [`MigrationReaper::pending_resumes`]).
    reaper_resume_state: Option<String>,
    reaper_resume_attempts: i64,
    started_age_secs: i64,
    stalled_secs: i64,
    /// E09 §9.1/§9.2: non-NULL once the source `MigrateVm` dispatch was
    /// released. Such a row can never be auto-resumed or rolled back.
    send_invoked_at: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_controlplane_store::test_util::TestDb;

    #[test]
    fn test_default_constants() {
        assert_eq!(DEFAULT_MIGRATION_STALL_TIMEOUT_SECS, 7200);
        assert_eq!(REAPER_INTERVAL_SECS, 60);
        assert_eq!(STALE_ROW_SECS, 90);
    }

    fn test_reaper(pool: StorePool, stall_timeout_secs: i64) -> MigrationReaper {
        MigrationReaper::new(
            pool,
            NodeClientPool::new(),
            "/tmp/chv-migration-reaper-test.sock".to_string(),
        )
        .with_timeout_secs(stall_timeout_secs)
    }

    /// Seed the minimum rows needed by the reaper. `started_offset_secs` and
    /// `updated_offset_secs` are relative to `now` (negative = in the past).
    async fn seed_migration(
        pool: &StorePool,
        id: &str,
        phase: &str,
        started_offset_secs: i64,
        updated_offset_secs: i64,
    ) {
        let vm_id = format!("vm-{id}");
        let operation_id = format!("op-{id}");

        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(&vm_id)
            .bind(&vm_id)
            .execute(pool)
            .await
            .expect("insert vm");

        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES (?, ?, 'vm', ?, 'Migrate', 'Running',
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .bind(&operation_id)
        .bind(format!("idem-{id}"))
        .bind(&vm_id)
        .execute(pool)
        .await
        .expect("insert operation");

        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, started_at, updated_at)
               VALUES (?, ?, ?, 'source-node', 'dest-node', ?,
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?),
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?))"#,
        )
        .bind(id)
        .bind(&operation_id)
        .bind(&vm_id)
        .bind(phase)
        .bind(format!("{started_offset_secs} seconds"))
        .bind(format!("{updated_offset_secs} seconds"))
        .execute(pool)
        .await
        .expect("insert migration");

        // Dispatch resolves the endpoint from the persisted node row
        // (ADR-029 §5). A row inserted without an advertisement keeps the
        // schema's Unix default, which is what these tests assume.
        for node in ["source-node", "dest-node"] {
            sqlx::query(
                "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)",
            )
            .bind(node)
            .bind(node)
            .bind(node)
            .execute(pool)
            .await
            .expect("seed node row");
        }
    }

    fn stuck_row(id: &str) -> StuckMigrationRow {
        StuckMigrationRow {
            migration_id: id.to_string(),
            operation_id: format!("op-{id}"),
            vm_id: format!("vm-{id}"),
            source_node_id: "source-node".to_string(),
            destination_node_id: "dest-node".to_string(),
            mode: "local_precopy".to_string(),
            phase: "Failed".to_string(),
            started_at: "ignored".to_string(),
            last_progress_at: "ignored".to_string(),
            interrupted_from_phase: None,
            interrupted_at: None,
            reaper_resume_state: Some("pending".to_string()),
            reaper_resume_attempts: 0,
            send_invoked_at: None,
            started_age_secs: 10_800,
            stalled_secs: 10_800,
        }
    }

    async fn migration_phase(pool: &StorePool, id: &str) -> String {
        sqlx::query_scalar("SELECT phase FROM migrations WHERE migration_id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("read migration phase")
    }

    async fn operation_status(pool: &StorePool, id: &str) -> String {
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
            .bind(format!("op-{id}"))
            .fetch_one(pool)
            .await
            .expect("read operation status")
    }

    /// (a) A migration that has been running for hours but is still reporting
    /// progress must NOT be reaped. This is the regression that the old
    /// `started_at` predicate caused.
    #[tokio::test]
    async fn old_started_at_with_recent_progress_is_not_reaped() {
        let test_db = TestDb::new().await;
        seed_migration(
            &test_db.pool,
            "long-but-healthy",
            "ConvergingDisk",
            -10_800, // started 3 hours ago
            -10,     // progress 10 seconds ago
        )
        .await;

        let reaper = test_reaper(test_db.pool.clone(), 60);
        reaper
            .reap_stuck_migrations()
            .await
            .expect("reaper tick should succeed");

        assert_eq!(
            migration_phase(&test_db.pool, "long-but-healthy").await,
            "ConvergingDisk",
            "a long-running migration with recent progress must not be reaped"
        );
        assert_eq!(
            operation_status(&test_db.pool, "long-but-healthy").await,
            "Running"
        );
    }

    /// (b) A migration with no progress within the stall timeout IS reaped,
    /// regardless of how recently it started.
    #[tokio::test]
    async fn stale_progress_is_reaped() {
        let test_db = TestDb::new().await;
        seed_migration(
            &test_db.pool,
            "stalled",
            "MemoryMigration",
            -10_800,
            -3_600, // no progress for an hour
        )
        .await;

        let reaper = test_reaper(test_db.pool.clone(), 60);
        reaper
            .reap_stuck_migrations()
            .await
            .expect("reaper tick should succeed");

        assert_eq!(migration_phase(&test_db.pool, "stalled").await, "Failed");
        assert_eq!(operation_status(&test_db.pool, "stalled").await, "Failed");
        let error_message: String =
            sqlx::query_scalar("SELECT error_message FROM migrations WHERE migration_id = ?")
                .bind("stalled")
                .fetch_one(&test_db.pool)
                .await
                .expect("read error message");
        assert!(
            error_message.contains("stalled"),
            "reap reason should distinguish a stall from a long-running migration: {error_message}"
        );

        // The resume intent must be durable and retried: the row is terminal
        // now, so a one-shot attempt inside the reap loop would strand the
        // source VM whenever the first attempt is refused.
        let (state, stalled_secs, attempts): (Option<String>, Option<i64>, i64) = sqlx::query_as(
            "SELECT reaper_resume_state, reaper_stalled_secs, reaper_resume_attempts \
             FROM migrations WHERE migration_id = ?",
        )
        .bind("stalled")
        .fetch_one(&test_db.pool)
        .await
        .expect("read resume bookkeeping");
        assert_eq!(state.as_deref(), Some("pending"));
        // The stall is computed from whole-second timestamps, so the elapsed
        // value may cross the next second boundary between seeding and the
        // reap tick.
        assert!(
            matches!(stalled_secs, Some(s) if (3_600..3_602).contains(&s)),
            "unexpected stalled_secs: {stalled_secs:?}"
        );
        assert!(attempts >= 1, "the reap tick must attempt the resume");

        // The reap ends control-plane ownership, so both detached agent tasks
        // must be queued for cancellation. The test socket is absent, so the
        // drain keeps the row pending rather than claiming a false success.
        let pending: i64 = sqlx::query_scalar(
            "SELECT agent_cancel_pending FROM migrations WHERE migration_id = ?",
        )
        .bind("stalled")
        .fetch_one(&test_db.pool)
        .await
        .expect("read agent cancel pending");
        assert_eq!(pending, 1, "the reaper must queue the agent-side cancel");

        reaper
            .reap_stuck_migrations()
            .await
            .expect("second reaper tick should succeed");
        let (state_after, attempts_after): (Option<String>, i64) = sqlx::query_as(
            "SELECT reaper_resume_state, reaper_resume_attempts FROM migrations WHERE migration_id = ?",
        )
        .bind("stalled")
        .fetch_one(&test_db.pool)
        .await
        .expect("read attempts");
        assert!(
            attempts_after > attempts,
            "an unresolved resume must be retried on the next tick ({attempts} -> {attempts_after}, state={state_after:?})"
        );
    }

    /// E09 §9.1: a shared migration reaped before the send marker is a
    /// pre-send failure. The reaper must resolve it as `RolledBack` (the
    /// source still owns the guest), release the destination's prepared
    /// tickets, and never queue an automatic source resume.
    #[tokio::test]
    async fn shared_pre_send_reap_rolls_back_and_releases_the_ticket() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_migration(&pool, "shared-stalled", "Transferring", -10_800, -3_600).await;
        sqlx::query(
            "UPDATE migrations SET mode = 'shared_storage_memory' \
             WHERE migration_id = 'shared-stalled'",
        )
        .execute(&pool)
        .await
        .expect("mark the row as shared storage");
        for node in ["source-node", "dest-node"] {
            sqlx::query(
                "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)",
            )
            .bind(node)
            .bind(node)
            .bind(node)
            .execute(&pool)
            .await
            .expect("insert node");
        }
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES ('vol-shared', 'vol-shared', 4096, 'nfs', 'raw', 1)",
        )
        .execute(&pool)
        .await
        .expect("insert volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, attached_vm_id) \
             VALUES ('vol-shared', 1, 'vm-shared-stalled')",
        )
        .execute(&pool)
        .await
        .expect("attach volume");

        let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        let source = chv_controlplane_types::domain::NodeId::new("source-node").unwrap();
        let dest = chv_controlplane_types::domain::NodeId::new("dest-node").unwrap();
        let volume = chv_controlplane_types::domain::ResourceId::new("vol-shared").unwrap();
        repo.acquire(
            &volume,
            &source,
            "op-shared-stalled",
            chv_controlplane_store::LeasePurpose::Write,
            chv_common::now_unix_ms(),
        )
        .await
        .expect("source lease");
        repo.prepare_handoff_batch(
            std::slice::from_ref(&volume),
            &dest,
            "op-shared-stalled",
            chv_common::now_unix_ms(),
        )
        .await
        .expect("prepare destination ticket");

        let reaper = test_reaper(pool.clone(), 60);
        reaper
            .reap_stuck_migrations()
            .await
            .expect("reaper tick should succeed");

        assert_eq!(
            migration_phase(&pool, "shared-stalled").await,
            "RolledBack",
            "a pre-send shared failure must not be recorded as Failed"
        );
        let lease = repo.get(&volume).await.unwrap().unwrap();
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::Held,
            "the source keeps write authority"
        );
        assert!(
            lease.handoff_destination_node_id.is_none(),
            "the abandoned destination ticket must be released"
        );
        assert_eq!(lease.owner_node_id, source);

        let resume: Option<String> = sqlx::query_scalar(
            "SELECT reaper_resume_state FROM migrations WHERE migration_id = 'shared-stalled'",
        )
        .fetch_one(&pool)
        .await
        .expect("read resume state");
        assert_eq!(
            resume.as_deref(),
            Some("blocked"),
            "shared storage must never be auto-resumed"
        );
    }

    /// Review finding: the reaper classifies from a scan snapshot. If the
    /// source send marker is written between that scan and the guarded UPDATE,
    /// a pre-send classification must not roll the migration back — the source
    /// is already in the send path and the only legal outcome is
    /// `NeedsAttention` (or forward completion by the state machine).
    #[tokio::test]
    async fn pre_send_reap_loses_to_a_send_marker_written_after_the_scan() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_migration(&pool, "marker-race", "Transferring", -10_800, -3_600).await;
        sqlx::query(
            "UPDATE migrations SET mode = 'shared_storage_memory', \
             send_invoked_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             WHERE migration_id = 'marker-race'",
        )
        .execute(&pool)
        .await
        .expect("simulate a marker written after the scan");

        // Snapshot shape the scan produced *before* the marker landed.
        let snapshot = StuckMigrationRow {
            migration_id: "marker-race".into(),
            operation_id: "op-marker-race".into(),
            vm_id: "vm-marker-race".into(),
            source_node_id: "source-node".into(),
            destination_node_id: "dest-node".into(),
            mode: "shared_storage_memory".into(),
            phase: "Transferring".into(),
            started_at: String::new(),
            last_progress_at: String::new(),
            interrupted_from_phase: None,
            interrupted_at: None,
            reaper_resume_state: None,
            reaper_resume_attempts: 0,
            started_age_secs: 10_800,
            stalled_secs: 3_600,
            send_invoked_at: None,
        };

        let reaper = test_reaper(pool.clone(), 60);
        let reaped = reaper
            .fail_migration(&snapshot)
            .await
            .expect("the guarded update should run");
        assert!(
            !reaped,
            "a pre-send classification must not land after the send marker"
        );
        assert_eq!(
            migration_phase(&pool, "marker-race").await,
            "Transferring",
            "the state machine still owns the row"
        );
    }

    /// Restart reconciliation must not hand any recovered row to the automatic
    /// resume pass. The row is terminal as soon as it is reconciled, so late
    /// progress reports are dropped and the reaper's "sender has been silent"
    /// gate cannot prove the agent-side task stopped. Operator-only recovery is
    /// the fail-safe choice for every interrupted phase.
    #[tokio::test]
    async fn restart_recovery_queues_no_automatic_source_resumes() {
        let test_db = TestDb::new().await;
        seed_migration(
            &test_db.pool,
            "restart-precopy",
            "ConvergingDisk",
            -10_800,
            -10,
        )
        .await;
        seed_migration(
            &test_db.pool,
            "restart-memory",
            "MemoryMigration",
            -10_800,
            -10,
        )
        .await;

        crate::migration::MigrationRegistry::new(test_db.pool.clone())
            .recover_after_restart()
            .await
            .expect("restart recovery should succeed");

        assert_eq!(
            migration_phase(&test_db.pool, "restart-precopy").await,
            "RolledBack"
        );
        assert_eq!(
            migration_phase(&test_db.pool, "restart-memory").await,
            "Failed"
        );

        for id in ["restart-precopy", "restart-memory"] {
            let resume_state: Option<String> = sqlx::query_scalar(
                "SELECT reaper_resume_state FROM migrations WHERE migration_id = ?",
            )
            .bind(id)
            .fetch_one(&test_db.pool)
            .await
            .expect("read resume state");
            assert_eq!(resume_state, None, "{id} must stay operator-only");
        }

        let reaper = test_reaper(test_db.pool.clone(), 60);
        let pending = reaper
            .pending_resumes()
            .await
            .expect("query pending resumes");
        assert!(
            pending.is_empty(),
            "restart-recovered rows must never be auto-resumed"
        );
    }

    /// An `unresolved` row that recovery marked and that later stalls in an
    /// ambiguous phase must be failed without entering the resume queue.
    #[tokio::test]
    async fn stalled_interrupted_memory_phase_is_failed_without_resume_intent() {
        let test_db = TestDb::new().await;
        seed_migration(
            &test_db.pool,
            "stalled-memory",
            "MemoryMigration",
            -10_800,
            -600,
        )
        .await;
        sqlx::query(
            r#"UPDATE migrations
               SET interrupted_from_phase = 'ConvergingDisk',
                   interrupted_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
               WHERE migration_id = 'stalled-memory'"#,
        )
        .execute(&test_db.pool)
        .await
        .expect("mark restart observation");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        reaper
            .reap_stuck_migrations()
            .await
            .expect("reap stalled migration");

        let (phase, resume_state): (String, Option<String>) = sqlx::query_as(
            "SELECT phase, reaper_resume_state FROM migrations \
             WHERE migration_id = 'stalled-memory'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "Failed");
        assert_eq!(
            resume_state.as_deref(),
            Some("blocked"),
            "a row that reached an ambiguous phase after a restart must not auto-resume"
        );
    }

    /// Defense in depth for rows that still carry a resume intent after a
    /// restart observed an ambiguous phase (for example an `unresolved` row
    /// that recovery could only mark): the reaper must fail it but refuse to
    /// resume the source.
    #[tokio::test]
    async fn restart_interrupted_memory_phase_blocks_auto_resume() {
        let test_db = TestDb::new().await;
        seed_migration(
            &test_db.pool,
            "interrupted-memory",
            "MemoryMigration",
            -10_800,
            -10,
        )
        .await;
        sqlx::query(
            r#"UPDATE migrations
               SET phase = 'Failed',
                   interrupted_from_phase = 'MemoryMigration',
                   interrupted_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   reaper_resume_state = 'pending',
                   reaper_stalled_secs = 10000
               WHERE migration_id = 'interrupted-memory'"#,
        )
        .execute(&test_db.pool)
        .await
        .expect("seed interrupted ambiguous migration");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        reaper
            .drain_pending_resumes()
            .await
            .expect("drain pending resumes");

        let (phase, resume_state): (String, Option<String>) = sqlx::query_as(
            "SELECT phase, reaper_resume_state FROM migrations \
             WHERE migration_id = 'interrupted-memory'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "Failed");
        assert_eq!(
            resume_state.as_deref(),
            Some("blocked"),
            "an ambiguous restart-interrupted phase must not be auto-resumed"
        );
    }

    /// A resume whose frozen pre-reap gap is below the quiescence floor must
    /// not defer forever: the effective silence grows with the time elapsed
    /// since the reap, so a later retry tick can satisfy the floor.
    #[tokio::test]
    async fn pending_resume_effective_silence_grows_after_reap() {
        let test_db = TestDb::new().await;
        seed_migration(&test_db.pool, "slow-retry", "MemoryMigration", -10_800, -70).await;

        // 60 s is below STALE_ROW_SECS (90): the frozen pre-reap gap alone
        // can never satisfy the resume gate.
        let reaper = test_reaper(test_db.pool.clone(), 60);
        reaper
            .reap_stuck_migrations()
            .await
            .expect("reaper tick should succeed");

        let frozen: Option<i64> =
            sqlx::query_scalar("SELECT reaper_stalled_secs FROM migrations WHERE migration_id = ?")
                .bind("slow-retry")
                .fetch_one(&test_db.pool)
                .await
                .expect("read frozen stall");
        let frozen = frozen.expect("reap must record the pre-reap gap");
        assert!(
            frozen < reaper.resume_quiescence_secs(),
            "scenario requires a frozen gap below the floor ({frozen} < {})",
            reaper.resume_quiescence_secs()
        );

        let before = reaper
            .pending_resumes()
            .await
            .expect("query pending resumes");
        assert_eq!(before.len(), 1);
        assert!(
            before[0].stalled_secs >= frozen,
            "effective silence starts at the frozen gap ({} >= {frozen})",
            before[0].stalled_secs
        );

        // Simulate 45 s of retry ticks by aging the reap timestamp.
        sqlx::query(
            "UPDATE migrations \
             SET updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-45 seconds') \
             WHERE migration_id = ?",
        )
        .bind("slow-retry")
        .execute(&test_db.pool)
        .await
        .expect("age the reap timestamp");

        let after = reaper
            .pending_resumes()
            .await
            .expect("query pending resumes");
        assert_eq!(after.len(), 1);
        // `julianday('now')` and the second-granularity `updated_at` text do
        // not round identically, so the integer-cast delta can come out one
        // second short of the nominal 45 s (observed 114 instead of 115).
        // The clamp is conservative (it can only under-report silence), so
        // assert growth with a small tolerance instead of exact arithmetic.
        assert!(
            after[0].stalled_secs > before[0].stalled_secs && after[0].stalled_secs >= frozen + 43,
            "effective silence must grow with time since the reap ({} -> {}, frozen {frozen})",
            before[0].stalled_secs,
            after[0].stalled_secs
        );
        assert!(
            after[0].stalled_secs >= reaper.resume_quiescence_secs(),
            "after enough retry time the resume gate must become satisfiable ({} >= {})",
            after[0].stalled_secs,
            reaper.resume_quiescence_secs()
        );
    }

    /// The retry pass must not starve a newly reaped migration behind 64 older
    /// rows whose resumes are permanently unresolvable (dead source node or a
    /// persistently failing RPC). Ordering only by `updated_at` would return
    /// the same oldest 64 rows on every tick.
    #[tokio::test]
    async fn pending_resume_backlog_rotates_through_new_rows() {
        let test_db = TestDb::new().await;

        for i in 0..64 {
            let id = format!("zombie-{i}");
            seed_migration(&test_db.pool, &id, "Failed", -10_800, -600).await;
            sqlx::query(
                "UPDATE migrations SET reaper_resume_state = 'pending', \
                 reaper_stalled_secs = 100, reaper_resume_attempts = 5 \
                 WHERE migration_id = ?",
            )
            .bind(&id)
            .execute(&test_db.pool)
            .await
            .expect("mark zombie pending");
        }

        // Most recent row: an `updated_at`-only ordering would put it last.
        seed_migration(&test_db.pool, "newcomer", "Failed", -10_800, 0).await;
        sqlx::query(
            "UPDATE migrations SET reaper_resume_state = 'pending', reaper_stalled_secs = 100 \
             WHERE migration_id = 'newcomer'",
        )
        .execute(&test_db.pool)
        .await
        .expect("mark newcomer pending");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        let rows = reaper
            .pending_resumes()
            .await
            .expect("query pending resumes");
        assert_eq!(rows.len(), 64);
        assert!(
            rows.iter().any(|row| row.migration_id == "newcomer"),
            "a newly reaped migration must not be starved behind 64 older unresolvable rows"
        );
    }

    /// A crash or a failed release write can leave a row in the in-flight
    /// `resuming` state. The next tick must reclaim it (not strand it forever)
    /// and release it to `pending` when it defers.
    #[tokio::test]
    async fn drain_reclaims_stranded_resuming_rows() {
        let test_db = TestDb::new().await;
        seed_migration(&test_db.pool, "stranded", "Failed", -10_800, -10_800).await;
        sqlx::query(
            "UPDATE migrations SET reaper_resume_state = 'resuming', \
             reaper_stalled_secs = 10_800 WHERE migration_id = 'stranded'",
        )
        .execute(&test_db.pool)
        .await
        .expect("strand the row in resuming");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        reaper
            .drain_pending_resumes()
            .await
            .expect("a stranded row is reclaimable");

        let state: Option<String> = sqlx::query_scalar(
            "SELECT reaper_resume_state FROM migrations WHERE migration_id = 'stranded'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read resume state");
        assert_eq!(
            state.as_deref(),
            Some("pending"),
            "a deferred resume must be released back to pending, not stranded"
        );
    }

    /// One scan's claim has exactly one winner. Before this guard the claim
    /// predicate accepted `resuming` as well as `pending`, so a second pass
    /// holding the same scan snapshot could claim (and resume) a row the first
    /// pass already owned.
    #[tokio::test]
    async fn pending_resume_claim_is_single_winner_from_one_scan() {
        let test_db = TestDb::new().await;
        seed_migration(&test_db.pool, "claim-once", "Failed", -10_800, -10_800).await;
        sqlx::query(
            "UPDATE migrations SET reaper_resume_state = 'pending', \
             reaper_stalled_secs = 10_800 WHERE migration_id = 'claim-once'",
        )
        .execute(&test_db.pool)
        .await
        .expect("mark pending");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        let rows = reaper
            .pending_resumes()
            .await
            .expect("query pending resumes");
        assert_eq!(rows.len(), 1);
        let row = &rows[0];

        assert!(
            reaper.claim_pending_resume(row).await.expect("first claim"),
            "the first pass must win the pending transition"
        );
        assert!(
            !reaper
                .claim_pending_resume(row)
                .await
                .expect("second claim"),
            "a second pass using the same scan snapshot must not claim the row"
        );

        let state: Option<String> = sqlx::query_scalar(
            "SELECT reaper_resume_state FROM migrations WHERE migration_id = 'claim-once'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read resume state");
        assert_eq!(state.as_deref(), Some("resuming"));
    }

    /// A `resuming` row stranded by a crash or a failed release write remains
    /// reclaimable, but every reclaim is a compare-and-swap on the attempt
    /// counter: one winner per scan snapshot, and a later scan (attempts
    /// advanced) is what recovers a genuinely stranded row.
    #[tokio::test]
    async fn stranded_resuming_row_reclaims_once_per_scan_snapshot() {
        let test_db = TestDb::new().await;
        seed_migration(&test_db.pool, "stranded-claim", "Failed", -10_800, -10_800).await;
        sqlx::query(
            "UPDATE migrations SET reaper_resume_state = 'resuming', \
             reaper_stalled_secs = 10_800, reaper_resume_attempts = 4 \
             WHERE migration_id = 'stranded-claim'",
        )
        .execute(&test_db.pool)
        .await
        .expect("strand the row in resuming");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        let rows = reaper
            .pending_resumes()
            .await
            .expect("query pending resumes");
        assert_eq!(rows.len(), 1);
        assert!(
            reaper
                .claim_pending_resume(&rows[0])
                .await
                .expect("reclaim stranded row"),
            "a stranded resuming row must be reclaimable"
        );
        assert!(
            !reaper
                .claim_pending_resume(&rows[0])
                .await
                .expect("second reclaim"),
            "the same scan snapshot cannot reclaim the row twice"
        );

        // The next tick's scan observes the advanced counter and may reclaim
        // the row again (the recovery path that un-strands a crashed pass).
        let next = reaper
            .pending_resumes()
            .await
            .expect("query pending resumes next tick");
        assert_eq!(next.len(), 1);
        assert!(next[0].reaper_resume_attempts > rows[0].reaper_resume_attempts);
        assert!(
            reaper
                .claim_pending_resume(&next[0])
                .await
                .expect("reclaim on later scan"),
            "a later scan must still be able to recover the stranded row"
        );
    }

    /// A clock jump backwards (or a heartbeat writer whose clock is ahead)
    /// can leave `last_seen_at` in the future. The old subtraction produced a
    /// negative age, which passed the `age <= MAX_AGE` liveness check and
    /// would have let the reaper resume a source underneath a live sender.
    #[tokio::test]
    async fn future_source_heartbeat_is_not_treated_as_live() {
        let test_db = TestDb::new().await;
        sqlx::query(
            "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) \
             VALUES ('source-node', 'source-node', 'source-node')",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed node");
        sqlx::query(
            "INSERT INTO node_observed_state \
                 (node_id, observed_generation, observed_state, last_seen_at) \
             VALUES ('source-node', 1, 'TenantReady', \
                     strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '+1 hour'))",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed future heartbeat");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        assert_eq!(
            reaper
                .source_node_heartbeat_age_secs("source-node")
                .await
                .expect("heartbeat query"),
            None,
            "a future-dated heartbeat must not count as fresh liveness evidence"
        );
    }

    /// A late agent-reported `Completed` that sets `blocked` during the tick
    /// must win over the resume pass's own release write.
    #[tokio::test]
    async fn late_block_wins_over_resume_release_write() {
        let test_db = TestDb::new().await;
        seed_migration(&test_db.pool, "block-race", "Failed", -10_800, -10_800).await;
        sqlx::query(
            "UPDATE migrations SET reaper_resume_state = 'pending', \
             reaper_stalled_secs = 10_800 WHERE migration_id = 'block-race'",
        )
        .execute(&test_db.pool)
        .await
        .expect("mark pending");
        sqlx::query(
            "CREATE TRIGGER block_resume_race \
             BEFORE UPDATE OF reaper_resume_attempts ON migrations \
             WHEN NEW.migration_id = 'block-race' \
             BEGIN \
                 UPDATE migrations SET reaper_resume_state = 'blocked' \
                 WHERE migration_id = 'block-race'; \
             END",
        )
        .execute(&test_db.pool)
        .await
        .expect("install race trigger");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        reaper
            .drain_pending_resumes()
            .await
            .expect("the race is not an error");

        let state: Option<String> = sqlx::query_scalar(
            "SELECT reaper_resume_state FROM migrations WHERE migration_id = 'block-race'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read resume state");
        assert_eq!(
            state.as_deref(),
            Some("blocked"),
            "the concurrent late-Completed block must not be clobbered"
        );
    }

    /// `fail_operation` must use the same terminal set as
    /// `OperationStatus::is_terminal()`: a cancelled operation stays cancelled,
    /// while an active `AwaitingOperatorInput` operation is failed (the
    /// migration it tracks is dead, so waiting for an operator forever is a
    /// stall).
    #[tokio::test]
    async fn fail_operation_matches_operation_status_terminal_set() {
        let test_db = TestDb::new().await;
        for (id, status) in [
            ("cancelled", "Cancelled"),
            ("awaiting", "AwaitingOperatorInput"),
        ] {
            seed_migration(&test_db.pool, id, "ConvergingDisk", -10_800, -3_600).await;
            sqlx::query("UPDATE operations SET status = ? WHERE operation_id = ?")
                .bind(status)
                .bind(format!("op-{id}"))
                .execute(&test_db.pool)
                .await
                .expect("set operation status");
        }

        let reaper = test_reaper(test_db.pool.clone(), 60);
        reaper
            .reap_stuck_migrations()
            .await
            .expect("reaper tick should succeed");

        assert_eq!(
            operation_status(&test_db.pool, "cancelled").await,
            "Cancelled",
            "a terminal Cancelled operation must not be rewritten"
        );
        assert_eq!(
            operation_status(&test_db.pool, "awaiting").await,
            "Failed",
            "an active AwaitingOperatorInput operation must be failed with its migration"
        );
    }

    /// (c) The resume gate must refuse while the sender's last progress is too
    /// recent. If it got past the gate, the bogus socket path would produce a
    /// connection error instead of `SkippedSenderActive`.
    #[tokio::test]
    async fn resume_source_vm_refuses_while_sender_progress_is_fresh() {
        let test_db = TestDb::new().await;
        seed_migration(&test_db.pool, "sender-active", "Failed", -10_800, 0).await;

        let reaper = test_reaper(test_db.pool.clone(), 60);
        let row = StuckMigrationRow {
            migration_id: "sender-active".to_string(),
            operation_id: "op-sender-active".to_string(),
            vm_id: "vm-sender-active".to_string(),
            source_node_id: "source-node".to_string(),
            destination_node_id: "dest-node".to_string(),
            mode: "local_precopy".to_string(),
            phase: "Failed".to_string(),
            started_at: "ignored".to_string(),
            last_progress_at: "ignored".to_string(),
            interrupted_from_phase: None,
            interrupted_at: None,
            reaper_resume_state: Some("pending".to_string()),
            reaper_resume_attempts: 0,
            send_invoked_at: None,
            started_age_secs: 10_800,
            stalled_secs: 5,
        };

        let outcome = reaper
            .resume_source_vm(&row)
            .await
            .expect("a skipped resume is not an error");

        assert_eq!(
            outcome,
            ResumeOutcome::SkippedSenderActive {
                last_progress_age_secs: 5,
                required_secs: 90,
            },
            "the reaper must not resume while the sender may still be streaming"
        );
    }

    /// A confirmed agent cancel must settle for one report interval before the
    /// source may be resumed: the agent can still have a terminal progress
    /// report queued, and a late `Completed` would have blocked the resume.
    #[tokio::test]
    async fn resume_source_vm_refuses_until_agent_cancel_settles() {
        let test_db = TestDb::new().await;
        seed_migration(&test_db.pool, "cancel-settling", "Failed", -10_800, -10_800).await;
        sqlx::query(
            "UPDATE migrations \
             SET agent_cancel_pending = 0, \
                 agent_cancel_confirmed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), \
                 reaper_resume_state = 'pending', reaper_stalled_secs = 10_800 \
             WHERE migration_id = 'cancel-settling'",
        )
        .execute(&test_db.pool)
        .await
        .expect("confirm cancel just now");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        let row = stuck_row("cancel-settling");
        let outcome = reaper
            .resume_source_vm(&row)
            .await
            .expect("a skipped resume is not an error");
        assert!(
            matches!(
                outcome,
                ResumeOutcome::SkippedCancelSettling {
                    required_secs: 30,
                    ..
                }
            ),
            "a just-confirmed cancel must not be resumed in the same tick: {outcome:?}"
        );
    }

    /// Once the settle window elapses the gate must fall through to the normal
    /// safety checks (it must not block the resume forever).
    #[tokio::test]
    async fn resume_source_vm_proceeds_after_agent_cancel_settles() {
        let test_db = TestDb::new().await;
        seed_migration(&test_db.pool, "cancel-settled", "Failed", -10_800, -10_800).await;
        sqlx::query(
            "UPDATE migrations \
             SET agent_cancel_pending = 0, \
                 agent_cancel_confirmed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-120 seconds'), \
                 reaper_resume_state = 'pending', reaper_stalled_secs = 10_800 \
             WHERE migration_id = 'cancel-settled'",
        )
        .execute(&test_db.pool)
        .await
        .expect("confirm cancel earlier");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        let mut row = stuck_row("cancel-settled");
        row.stalled_secs = 5;
        let outcome = reaper
            .resume_source_vm(&row)
            .await
            .expect("a skipped resume is not an error");
        assert_eq!(
            outcome,
            ResumeOutcome::SkippedSenderActive {
                last_progress_age_secs: 5,
                required_secs: 90,
            },
            "a settled cancel must fall through to the sender-silence gate"
        );
    }

    /// Once the cancel has settled and the sender is silent, a real agent
    /// resume succeeds end to end (`resume_vm` over UDS).
    #[tokio::test]
    async fn resume_source_vm_resumes_after_cancel_settles() {
        use chv_agent_core::connectivity::ConnectivityState;
        use chv_agent_core::state_machine::NodeState;
        use chv_agent_core::{AgentAuth, AgentServer, NodeCache, VmRuntime};
        use chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter;
        use std::os::unix::fs::MetadataExt;

        const TOKEN: &str = "agent-token-0123456789abcdef0123456789";

        let test_db = TestDb::new().await;
        seed_migration(&test_db.pool, "settled-resume", "Failed", -10_800, -10_800).await;
        sqlx::query(
            "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) \
             VALUES ('source-node', 'source-node', 'source-node')",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed source node");
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
             VALUES ('vm-settled-resume', 1, 'source-node')",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed placement");
        sqlx::query(
            "INSERT INTO node_observed_state \
                 (node_id, observed_generation, observed_state, last_seen_at) \
             VALUES ('source-node', 1, 'TenantReady', \
                     strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed heartbeat");
        sqlx::query(
            "UPDATE migrations \
             SET agent_cancel_pending = 0, \
                 agent_cancel_confirmed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-120 seconds'), \
                 reaper_resume_state = 'pending', reaper_stalled_secs = 10_800 \
             WHERE migration_id = 'settled-resume'",
        )
        .execute(&test_db.pool)
        .await
        .expect("confirm cancel earlier");

        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("source.sock");
        let mut cache = NodeCache::new("source-node");
        cache.node_state = NodeState::TenantReady.as_str().to_string();
        cache.connectivity_state = ConnectivityState::Connected;
        let uid = std::fs::metadata("/proc/self").expect("read own uid").uid();
        let agent = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            dir.path().join("stord.sock"),
            dir.path().join("nwd.sock"),
            None,
            dir.path().join("runtime"),
        )
        .with_authority_mode(chv_agent_core::config::AgentAuthorityMode::Legacy)
        .with_agent_auth(AgentAuth::new(TOKEN, false, vec![uid]));
        let serving = agent.clone();
        let serving_socket = socket.clone();
        tokio::spawn(async move {
            let _ = serving.serve(&serving_socket).await;
        });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(socket.exists(), "agent socket was not bound");

        let reaper = MigrationReaper::new(
            test_db.pool.clone(),
            NodeClientPool::new().with_auth_token(TOKEN),
            socket.to_string_lossy().into_owned(),
        );
        let outcome = reaper
            .resume_source_vm(&stuck_row("settled-resume"))
            .await
            .expect("a resume after the settle window succeeds");
        assert_eq!(
            outcome,
            ResumeOutcome::Resumed,
            "a settled, silent, live source node must be resumed"
        );
    }

    /// The resume gate must refuse while the durable agent cancel is still
    /// pending. Otherwise the source VM can be unpaused underneath a detached
    /// sender that has not been signalled yet.
    #[tokio::test]
    async fn resume_source_vm_refuses_while_agent_cancel_is_pending() {
        let test_db = TestDb::new().await;
        seed_migration(&test_db.pool, "cancel-pending", "Failed", -10_800, -10_800).await;
        sqlx::query(
            "UPDATE migrations \
             SET agent_cancel_pending = 1, reaper_resume_state = 'pending', \
                 reaper_stalled_secs = 10_800 \
             WHERE migration_id = 'cancel-pending'",
        )
        .execute(&test_db.pool)
        .await
        .expect("mark cancel pending");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        let row = StuckMigrationRow {
            migration_id: "cancel-pending".to_string(),
            operation_id: "op-cancel-pending".to_string(),
            vm_id: "vm-cancel-pending".to_string(),
            source_node_id: "source-node".to_string(),
            destination_node_id: "dest-node".to_string(),
            mode: "local_precopy".to_string(),
            phase: "Failed".to_string(),
            started_at: "ignored".to_string(),
            last_progress_at: "ignored".to_string(),
            interrupted_from_phase: None,
            interrupted_at: None,
            reaper_resume_state: Some("pending".to_string()),
            reaper_resume_attempts: 0,
            send_invoked_at: None,
            started_age_secs: 10_800,
            stalled_secs: 10_800,
        };

        let outcome = reaper
            .resume_source_vm(&row)
            .await
            .expect("a deferred resume is not an error");

        assert_eq!(outcome, ResumeOutcome::SkippedAgentCancelPending);
    }

    /// A permanently refused cancel clears `agent_cancel_pending` so the drain
    /// stops retrying, but it is not a confirmation: the source VM must stay
    /// paused for operator review.
    #[tokio::test]
    async fn resume_source_vm_refuses_after_permanent_cancel_refusal() {
        let test_db = TestDb::new().await;
        seed_migration(&test_db.pool, "cancel-refused", "Failed", -10_800, -10_800).await;
        sqlx::query(
            "UPDATE migrations \
             SET agent_cancel_pending = 0, \
                 agent_cancel_last_error = 'agent does not implement CancelMigration', \
                 reaper_resume_state = 'pending', reaper_stalled_secs = 10_800 \
             WHERE migration_id = 'cancel-refused'",
        )
        .execute(&test_db.pool)
        .await
        .expect("park refused cancel");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        let row = StuckMigrationRow {
            migration_id: "cancel-refused".to_string(),
            operation_id: "op-cancel-refused".to_string(),
            vm_id: "vm-cancel-refused".to_string(),
            source_node_id: "source-node".to_string(),
            destination_node_id: "dest-node".to_string(),
            mode: "local_precopy".to_string(),
            phase: "Failed".to_string(),
            started_at: "ignored".to_string(),
            last_progress_at: "ignored".to_string(),
            interrupted_from_phase: None,
            interrupted_at: None,
            reaper_resume_state: Some("pending".to_string()),
            reaper_resume_attempts: 0,
            send_invoked_at: None,
            started_age_secs: 10_800,
            stalled_secs: 10_800,
        };

        let outcome = reaper
            .resume_source_vm(&row)
            .await
            .expect("a deferred resume is not an error");

        assert_eq!(
            outcome,
            ResumeOutcome::SkippedAgentCancelRefused {
                reason: "agent does not implement CancelMigration".to_string()
            }
        );
    }

    /// A late agent-reported `Completed` marks the row blocked (the destination
    /// may own the VM). Even if the resume pass already selected it, the
    /// re-read must refuse to resume.
    #[tokio::test]
    async fn resume_source_vm_refuses_after_late_completed_block() {
        let test_db = TestDb::new().await;
        seed_migration(&test_db.pool, "late-complete", "Failed", -10_800, -10_800).await;
        sqlx::query(
            "UPDATE migrations \
             SET reaper_resume_state = 'blocked', reaper_stalled_secs = 10_800 \
             WHERE migration_id = 'late-complete'",
        )
        .execute(&test_db.pool)
        .await
        .expect("block resume");

        let reaper = test_reaper(test_db.pool.clone(), 60);
        let row = StuckMigrationRow {
            migration_id: "late-complete".to_string(),
            operation_id: "op-late-complete".to_string(),
            vm_id: "vm-late-complete".to_string(),
            source_node_id: "source-node".to_string(),
            destination_node_id: "dest-node".to_string(),
            mode: "local_precopy".to_string(),
            phase: "Failed".to_string(),
            started_at: "ignored".to_string(),
            last_progress_at: "ignored".to_string(),
            interrupted_from_phase: None,
            interrupted_at: None,
            reaper_resume_state: Some("pending".to_string()),
            reaper_resume_attempts: 0,
            send_invoked_at: None,
            started_age_secs: 10_800,
            stalled_secs: 10_800,
        };

        let outcome = reaper
            .resume_source_vm(&row)
            .await
            .expect("a blocked resume is not an error");
        assert_eq!(outcome, ResumeOutcome::SkippedResumeBlocked);
    }

    /// ADR-056 §5: a persisted terminal migration refusal (including every
    /// MIGRATION_TLS_* preflight code) must never be auto-resumed or retried
    /// by the reaper. The drain marks the row `blocked` for operator review
    /// without contacting any agent or mutating the operation status.
    #[tokio::test]
    async fn resume_source_vm_refuses_terminal_tls_refusal_and_drain_blocks() {
        for code in chv_common::migration_tls::MIGRATION_TLS_REFUSAL_CODES {
            let test_db = TestDb::new().await;
            let id = format!("tls-refusal-{code}");
            seed_migration(&test_db.pool, &id, "Failed", -10_800, -10_800).await;
            sqlx::query(
                "UPDATE operations SET status = 'Failed', error_code = ?, error_message = ? \
                 WHERE operation_id = ?",
            )
            .bind(*code)
            .bind(format!("synthetic refusal {code}"))
            .bind(format!("op-{id}"))
            .execute(&test_db.pool)
            .await
            .expect("record terminal refusal cause");
            sqlx::query(
                "UPDATE migrations \
                 SET reaper_resume_state = 'pending', reaper_stalled_secs = 10_800, \
                     migration_lane = 'legacy' WHERE migration_id = ?",
            )
            .bind(&id)
            .execute(&test_db.pool)
            .await
            .expect("queue pending resume");

            let reaper = test_reaper(test_db.pool.clone(), 60);
            let row = StuckMigrationRow {
                reaper_resume_state: Some("pending".to_string()),
                ..stuck_row(&id)
            };
            let outcome = reaper
                .resume_source_vm(&row)
                .await
                .expect("terminal refusal is a skip, not an error");
            assert_eq!(
                outcome,
                ResumeOutcome::SkippedTerminalRefusal {
                    code: (*code).to_string()
                },
                "the reaper must refuse to auto-resume {code}"
            );

            reaper
                .drain_pending_resumes()
                .await
                .expect("drain completes without retrying the refusal");
            let (resume_state, status, error_code): (Option<String>, String, Option<String>) =
                sqlx::query_as(
                    "SELECT m.reaper_resume_state, o.status, o.error_code \
                     FROM migrations m JOIN operations o ON o.operation_id = m.operation_id \
                     WHERE m.migration_id = ?",
                )
                .bind(&id)
                .fetch_one(&test_db.pool)
                .await
                .expect("read drained row");
            assert_eq!(
                resume_state.as_deref(),
                Some("blocked"),
                "{code} must be parked blocked for operator review"
            );
            assert_eq!(status, "Failed");
            assert_eq!(error_code.as_deref(), Some(*code));
        }
    }

    // ---------------------------------------------------------------------
    // #656: detached agent-task cancellation drain
    // ---------------------------------------------------------------------

    use control_plane_node_api::control_plane_node_api as proto;
    use std::sync::{Arc, Mutex};
    use tokio_stream::wrappers::UnixListenerStream;

    #[derive(Default)]
    struct FakeCancelState {
        cancelled: bool,
        unimplemented: bool,
        invalid_argument: bool,
        delay: Option<Duration>,
        expected_token: Option<String>,
        requests: Mutex<Vec<proto::CancelMigrationRequest>>,
    }

    struct FakeCancelAgent {
        state: Arc<FakeCancelState>,
    }

    #[tonic::async_trait]
    impl proto::migration_control_service_server::MigrationControlService for FakeCancelAgent {
        async fn cancel_migration(
            &self,
            req: tonic::Request<proto::CancelMigrationRequest>,
        ) -> Result<tonic::Response<proto::CancelMigrationResponse>, tonic::Status> {
            if let Some(expected) = &self.state.expected_token {
                let got = req
                    .metadata()
                    .get(chv_common::NODE_AUTH_METADATA_KEY)
                    .and_then(|v| v.to_str().ok());
                if got != Some(expected.as_str()) {
                    return Err(tonic::Status::unauthenticated("bad agent token"));
                }
            }
            if self.state.unimplemented {
                return Err(tonic::Status::unimplemented("cancel_migration unsupported"));
            }
            if self.state.invalid_argument {
                return Err(tonic::Status::invalid_argument(
                    "this node is not the migration target",
                ));
            }
            if let Some(delay) = self.state.delay {
                tokio::time::sleep(delay).await;
            }
            let inner = req.into_inner();
            self.state
                .requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(inner);
            let outcome = if self.state.cancelled {
                "cancelled"
            } else {
                "not_tracked"
            };
            Ok(tonic::Response::new(proto::CancelMigrationResponse {
                cancelled: self.state.cancelled,
                outcome: outcome.to_string(),
            }))
        }
    }

    fn fake_state(cancelled: bool) -> Arc<FakeCancelState> {
        Arc::new(FakeCancelState {
            cancelled,
            ..FakeCancelState::default()
        })
    }

    fn spawn_cancel_agent(
        socket: &std::path::Path,
        state: Arc<FakeCancelState>,
    ) -> tokio::task::JoinHandle<()> {
        let listener = tokio::net::UnixListener::bind(socket).expect("bind fake cancel agent");
        let incoming = UnixListenerStream::new(listener);
        tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(
                    proto::migration_control_service_server::MigrationControlServiceServer::new(
                        FakeCancelAgent { state },
                    ),
                )
                .serve_with_incoming(incoming)
                .await;
        })
    }

    fn per_node_pattern(dir: &std::path::Path) -> (String, std::path::PathBuf, std::path::PathBuf) {
        (
            dir.join("{node_id}.sock").to_string_lossy().into_owned(),
            dir.join("source-node.sock"),
            dir.join("dest-node.sock"),
        )
    }

    async fn seed_pending_cancel(pool: &StorePool, id: &str) {
        seed_migration(pool, id, "Failed", -100, -100).await;
        sqlx::query("UPDATE migrations SET agent_cancel_pending = 1 WHERE migration_id = ?")
            .bind(id)
            .execute(pool)
            .await
            .expect("mark agent cancel pending");
    }

    async fn cancel_state(
        pool: &StorePool,
        id: &str,
    ) -> (i64, Option<String>, i64, Option<String>) {
        sqlx::query_as(
            "SELECT agent_cancel_pending, agent_cancel_confirmed_at, agent_cancel_attempts, \
             agent_cancel_last_error FROM migrations WHERE migration_id = ?",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("read agent cancel state")
    }

    fn requests(state: &FakeCancelState) -> Vec<proto::CancelMigrationRequest> {
        state
            .requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Both detached task owners (source and destination) are signalled, with
    /// the exact operation id and node identity the control plane recorded.
    #[tokio::test]
    async fn drain_confirms_both_agents_and_clears_pending_flag() {
        let test_db = TestDb::new().await;
        seed_pending_cancel(&test_db.pool, "orphan").await;

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_state = fake_state(true);
        let dest_state = fake_state(true);
        let source_server = spawn_cancel_agent(&source_socket, source_state.clone());
        let dest_server = spawn_cancel_agent(&dest_socket, dest_state.clone());
        let reaper =
            MigrationReaper::new(test_db.pool.clone(), NodeClientPool::new(), pattern.clone());

        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("drain is best-effort");

        for (state, expected_node) in [(&source_state, "source-node"), (&dest_state, "dest-node")] {
            let seen = requests(state);
            assert_eq!(seen.len(), 1, "each endpoint must be signalled once");
            assert_eq!(seen[0].node_id, expected_node);
            assert_eq!(seen[0].operation_id, "op-orphan");
            assert_eq!(seen[0].migration_id, "orphan");
        }

        let (pending, confirmed_at, attempts, last_error) =
            cancel_state(&test_db.pool, "orphan").await;
        assert_eq!(pending, 0, "a confirmed cancel must clear the flag");
        assert!(confirmed_at.is_some());
        assert_eq!(attempts, 1);
        assert!(last_error.is_none());

        // A cleared row is not attempted again.
        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("second drain");
        assert_eq!(cancel_state(&test_db.pool, "orphan").await.2, 1);
        assert_eq!(requests(&source_state).len(), 1);
        assert_eq!(requests(&dest_state).len(), 1);
        source_server.abort();
        dest_server.abort();
    }

    /// `not_tracked` means the agent restarted or the task already finished.
    /// It is terminal for the control plane and must clear the flag.
    #[tokio::test]
    async fn drain_treats_not_tracked_as_success() {
        let test_db = TestDb::new().await;
        seed_pending_cancel(&test_db.pool, "already-gone").await;

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_cancel_agent(&source_socket, fake_state(false));
        let dest_server = spawn_cancel_agent(&dest_socket, fake_state(false));
        let reaper = MigrationReaper::new(test_db.pool.clone(), NodeClientPool::new(), pattern);

        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("drain is best-effort");

        let (pending, confirmed_at, attempts, _) =
            cancel_state(&test_db.pool, "already-gone").await;
        assert_eq!(pending, 0);
        assert!(confirmed_at.is_some());
        assert_eq!(attempts, 1);
        source_server.abort();
        dest_server.abort();
    }

    /// An unreachable endpoint keeps the flag set so a later tick retries.
    /// The tick itself still succeeds (best-effort side channel).
    #[tokio::test]
    async fn drain_leaves_unreachable_cancel_pending() {
        let test_db = TestDb::new().await;
        seed_pending_cancel(&test_db.pool, "unreachable").await;

        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("no-such-{node_id}.sock");
        let reaper = MigrationReaper::new(
            test_db.pool.clone(),
            NodeClientPool::new(),
            missing.to_string_lossy().into_owned(),
        );

        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("an unreachable agent is not a reaper error");

        let (pending, confirmed_at, attempts, _) = cancel_state(&test_db.pool, "unreachable").await;
        assert_eq!(pending, 1, "the row must be retried on the next tick");
        assert!(confirmed_at.is_none());
        assert_eq!(attempts, 1);
    }

    /// One reachable endpoint is not enough to clear the flag; the next tick
    /// retries both (the already-cancelled one reports `not_tracked`).
    #[tokio::test]
    async fn drain_retries_both_when_one_endpoint_is_unreachable() {
        let test_db = TestDb::new().await;
        seed_pending_cancel(&test_db.pool, "partial").await;

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, _dest_socket) = per_node_pattern(dir.path());
        let source_state = fake_state(true);
        let source_server = spawn_cancel_agent(&source_socket, source_state.clone());
        let reaper = MigrationReaper::new(test_db.pool.clone(), NodeClientPool::new(), pattern);

        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("drain is best-effort");
        let (pending, confirmed_at, attempts, _) = cancel_state(&test_db.pool, "partial").await;
        assert_eq!(pending, 1);
        assert!(confirmed_at.is_none());
        assert_eq!(attempts, 1);

        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("second drain");
        assert_eq!(cancel_state(&test_db.pool, "partial").await.2, 2);
        assert_eq!(
            requests(&source_state).len(),
            2,
            "the reachable endpoint is retried after a partial tick"
        );
        assert_eq!(cancel_state(&test_db.pool, "partial").await.0, 1);
        source_server.abort();
    }

    /// A permanent refusal on one endpoint must not short-circuit the other
    /// endpoint's retry: that task may still be cancellable, so the row stays
    /// pending until every endpoint has either confirmed or refused.
    #[tokio::test]
    async fn drain_keeps_pending_when_other_endpoint_is_still_retryable() {
        let test_db = TestDb::new().await;
        seed_pending_cancel(&test_db.pool, "partial-permanent").await;

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, _dest_socket) = per_node_pattern(dir.path());
        let source_state = Arc::new(FakeCancelState {
            unimplemented: true,
            ..FakeCancelState::default()
        });
        let source_server = spawn_cancel_agent(&source_socket, source_state);
        let reaper = MigrationReaper::new(test_db.pool.clone(), NodeClientPool::new(), pattern);

        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("drain is best-effort");

        let (pending, confirmed_at, _attempts, last_error) =
            cancel_state(&test_db.pool, "partial-permanent").await;
        assert_eq!(
            pending, 1,
            "a retryable endpoint still owes an attempt; the row must stay queued"
        );
        assert!(confirmed_at.is_none());
        assert!(
            last_error.is_none(),
            "the row must not be parked while an endpoint can still be retried"
        );
        source_server.abort();
    }

    /// A permanent refusal (`Unimplemented`: core-managed or pre-#656 agent)
    /// must not retry forever or masquerade as a confirmed cancel.
    #[tokio::test]
    async fn drain_parks_permanently_refused_cancel() {
        let test_db = TestDb::new().await;
        seed_pending_cancel(&test_db.pool, "unsupported").await;

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_state = Arc::new(FakeCancelState {
            unimplemented: true,
            ..FakeCancelState::default()
        });
        let dest_state = Arc::new(FakeCancelState {
            unimplemented: true,
            ..FakeCancelState::default()
        });
        let source_server = spawn_cancel_agent(&source_socket, source_state.clone());
        let dest_server = spawn_cancel_agent(&dest_socket, dest_state.clone());
        let reaper =
            MigrationReaper::new(test_db.pool.clone(), NodeClientPool::new(), pattern.clone());

        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("a refusal is not a drain error");

        let (pending, confirmed_at, attempts, last_error) =
            cancel_state(&test_db.pool, "unsupported").await;
        assert_eq!(pending, 0, "a permanent refusal must be parked");
        assert!(confirmed_at.is_none(), "refusal is not a cancellation");
        assert_eq!(attempts, 1);
        assert!(last_error
            .as_deref()
            .is_some_and(|e| e.contains("does not implement")));

        // No further attempts.
        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("second drain");
        assert_eq!(cancel_state(&test_db.pool, "unsupported").await.2, 1);
        source_server.abort();
        dest_server.abort();
    }

    /// `InvalidArgument` is permanent too: a misrouted or malformed cancel
    /// must be parked, not retried forever (the same safety as `Unimplemented`).
    #[tokio::test]
    async fn drain_parks_invalid_argument_refusal() {
        let test_db = TestDb::new().await;
        seed_pending_cancel(&test_db.pool, "misrouted").await;

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_state = Arc::new(FakeCancelState {
            invalid_argument: true,
            ..FakeCancelState::default()
        });
        let dest_state = Arc::new(FakeCancelState {
            invalid_argument: true,
            ..FakeCancelState::default()
        });
        let source_server = spawn_cancel_agent(&source_socket, source_state);
        let dest_server = spawn_cancel_agent(&dest_socket, dest_state);
        let reaper = MigrationReaper::new(test_db.pool.clone(), NodeClientPool::new(), pattern);

        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("drain is best-effort");

        let (pending, confirmed_at, attempts, last_error) =
            cancel_state(&test_db.pool, "misrouted").await;
        assert_eq!(pending, 0, "a permanent refusal must be parked");
        assert!(confirmed_at.is_none(), "refusal is not a cancellation");
        assert_eq!(attempts, 1);
        assert!(last_error
            .as_deref()
            .is_some_and(|e| e.contains("rejected cancel")));

        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("second drain");
        assert_eq!(
            cancel_state(&test_db.pool, "misrouted").await.2,
            1,
            "a parked row must not be retried"
        );
        source_server.abort();
        dest_server.abort();
    }

    /// `NodeClient` must attach the configured agent bearer token to the
    /// cancel RPC; the wrong token is a retryable failure, not a confirmation.
    #[tokio::test]
    async fn drain_attaches_agent_token() {
        let test_db = TestDb::new().await;
        seed_pending_cancel(&test_db.pool, "authed").await;

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let state = Arc::new(FakeCancelState {
            cancelled: true,
            expected_token: Some("agent-token-0123456789abcdef0123456789".to_string()),
            ..FakeCancelState::default()
        });
        let source_server = spawn_cancel_agent(&source_socket, state.clone());
        let dest_server = spawn_cancel_agent(&dest_socket, state.clone());

        let wrong = MigrationReaper::new(
            test_db.pool.clone(),
            NodeClientPool::new().with_auth_token("wrong-token"),
            pattern.clone(),
        );
        wrong
            .drain_pending_agent_cancels()
            .await
            .expect("wrong token is a retryable RPC error");
        assert_eq!(cancel_state(&test_db.pool, "authed").await.0, 1);
        assert!(requests(&state).is_empty());

        let right = MigrationReaper::new(
            test_db.pool.clone(),
            NodeClientPool::new().with_auth_token("agent-token-0123456789abcdef0123456789"),
            pattern,
        );
        right
            .drain_pending_agent_cancels()
            .await
            .expect("correct token is accepted");
        let (pending, confirmed_at, attempts, _) = cancel_state(&test_db.pool, "authed").await;
        assert_eq!(pending, 0);
        assert!(confirmed_at.is_some());
        assert_eq!(attempts, 2);
        assert_eq!(requests(&state).len(), 2);
        source_server.abort();
        dest_server.abort();
    }

    /// A slow agent is bounded by the per-call timeout and retried later.
    #[tokio::test]
    async fn drain_times_out_slow_agent_and_retries() {
        let test_db = TestDb::new().await;
        seed_pending_cancel(&test_db.pool, "slow").await;

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let state = Arc::new(FakeCancelState {
            cancelled: true,
            delay: Some(Duration::from_millis(500)),
            ..FakeCancelState::default()
        });
        let source_server = spawn_cancel_agent(&source_socket, state.clone());
        let dest_server = spawn_cancel_agent(&dest_socket, state);
        let reaper = MigrationReaper::new(test_db.pool.clone(), NodeClientPool::new(), pattern)
            .with_pending_cancel_timeout(Duration::from_millis(50));

        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("a timeout is not a drain error");

        let (pending, confirmed_at, attempts, _) = cancel_state(&test_db.pool, "slow").await;
        assert_eq!(pending, 1);
        assert!(confirmed_at.is_none());
        assert_eq!(attempts, 1);
        source_server.abort();
        dest_server.abort();
    }

    /// A socket that accepts but never completes the HTTP/2 handshake must not
    /// stall the reap loop; the connect itself is bounded.
    #[tokio::test]
    async fn drain_bounds_connect_handshake() {
        let test_db = TestDb::new().await;
        seed_pending_cancel(&test_db.pool, "wedged").await;

        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("wedged.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind wedged socket");
        // Never accept; a client connect/handshake cannot complete.
        let reaper = MigrationReaper::new(
            test_db.pool.clone(),
            NodeClientPool::new(),
            socket.to_string_lossy().into_owned(),
        )
        .with_pending_cancel_timeout(Duration::from_millis(50));

        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("a wedged connect is not a drain error");

        let (pending, _, attempts, _) = cancel_state(&test_db.pool, "wedged").await;
        assert_eq!(pending, 1);
        assert_eq!(attempts, 1);
        drop(listener);
    }

    /// Full composition: the real `NodeClient` (bearer-token metadata,
    /// circuit breaker, timeout) talks to the real `AgentServer` (peer-UID
    /// gate, auth interceptor, migration registry) over UDS.
    #[tokio::test]
    async fn cancel_rpc_composes_with_real_agent_auth_and_registry() {
        use chv_agent_core::connectivity::ConnectivityState;
        use chv_agent_core::state_machine::NodeState;
        use chv_agent_core::{AgentAuth, AgentServer, NodeCache, VmRuntime};
        use chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter;
        use std::os::unix::fs::MetadataExt;
        use tokio_util::sync::CancellationToken;

        const TOKEN: &str = "agent-token-0123456789abcdef0123456789";

        let test_db = TestDb::new().await;
        seed_pending_cancel(&test_db.pool, "e2e").await;
        // One real agent serves both endpoints for this test; the store's row
        // normally names distinct nodes, and self-migration is rejected
        // elsewhere in the control plane.
        sqlx::query(
            "UPDATE migrations SET destination_node_id = source_node_id WHERE migration_id = 'e2e'",
        )
        .execute(&test_db.pool)
        .await
        .expect("collapse endpoints for the single-agent test");

        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("agent.sock");
        let mut cache = NodeCache::new("source-node");
        cache.node_state = NodeState::TenantReady.as_str().to_string();
        cache.connectivity_state = ConnectivityState::Connected;
        let uid = std::fs::metadata("/proc/self").expect("read own uid").uid();
        let agent = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            dir.path().join("stord.sock"),
            dir.path().join("nwd.sock"),
            None,
            dir.path().join("runtime"),
        )
        .with_authority_mode(chv_agent_core::config::AgentAuthorityMode::Legacy)
        .with_agent_auth(AgentAuth::new(TOKEN, false, vec![uid]));

        let serving = agent.clone();
        let serving_socket = socket.clone();
        tokio::spawn(async move {
            let _ = serving.serve(&serving_socket).await;
        });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(socket.exists(), "agent socket was not bound");

        let cancel_token = CancellationToken::new();
        let task = tokio::spawn(std::future::pending::<()>());
        agent
            .migration_tasks
            .set_cancel_grace(Duration::from_millis(50));
        agent.migration_tasks.insert(
            "op-e2e".to_string(),
            task.abort_handle(),
            cancel_token.clone(),
        );

        // Model the production completion reaper: the registry entry is
        // removed only after the future resolves. The served RPC waits for
        // that before confirming, so the drain must succeed promptly.
        let registry = agent.migration_tasks.clone();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let result = task.await;
            registry.remove("op-e2e");
            let _ = finished_tx.send(result);
        });

        let reaper = MigrationReaper::new(
            test_db.pool.clone(),
            NodeClientPool::new().with_auth_token(TOKEN),
            socket.to_string_lossy().into_owned(),
        )
        .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .drain_pending_agent_cancels()
            .await
            .expect("drain with a real agent");

        let (pending, confirmed_at, attempts, last_error) =
            cancel_state(&test_db.pool, "e2e").await;
        assert_eq!(pending, 0, "the real agent must confirm the cancel");
        assert!(confirmed_at.is_some());
        assert_eq!(attempts, 1);
        assert!(last_error.is_none());
        assert!(cancel_token.is_cancelled());
        assert!(finished_rx
            .await
            .expect("completion reaper")
            .expect_err("tracked task must be aborted")
            .is_cancelled());
    }

    // ---------------------------------------------------------------------
    // P7-5: Core-lane migration reaper retirement tests
    // ---------------------------------------------------------------------

    #[derive(Clone)]
    enum FakeOperationStatus {
        Unimplemented,
        Response(Box<proto::GetOperationStatusResponse>),
    }

    impl FakeOperationStatus {
        fn response(response: proto::GetOperationStatusResponse) -> Self {
            Self::Response(Box::new(response))
        }
    }

    struct FakeCoreNodeState {
        node_id: String,
        observe_status: i32,
        observe_version: u64,
        observe_power: String,
        observed_at_ms: i64,
        cancel_cancelled: bool,
        cancel_outcome: String,
        cancel_grpc_code: Mutex<Option<tonic::Code>>,
        operation_status: Mutex<FakeOperationStatus>,
        operation_status_on_cancel: Mutex<Option<FakeOperationStatus>>,
        cancel_requests: Mutex<Vec<proto::CancelMigrationRequest>>,
        status_requests: Mutex<Vec<proto::GetOperationStatusRequest>>,
        observe_requests: Mutex<Vec<proto::ObserveVmCoreStateRequest>>,
        resume_requests: Mutex<Vec<proto::ResumeVmRequest>>,
    }

    impl FakeCoreNodeState {
        fn source(observed_at_ms: i64) -> Arc<Self> {
            Arc::new(Self {
                node_id: "source-node".to_string(),
                observe_status: proto::ObserveVmCoreStateStatus::Found as i32,
                observe_version: 11,
                observe_power: "running".to_string(),
                observed_at_ms,
                cancel_cancelled: true,
                cancel_outcome: "cancelled".to_string(),
                cancel_grpc_code: Mutex::new(None),
                operation_status: Mutex::new(FakeOperationStatus::Unimplemented),
                operation_status_on_cancel: Mutex::new(None),
                cancel_requests: Mutex::new(Vec::new()),
                status_requests: Mutex::new(Vec::new()),
                observe_requests: Mutex::new(Vec::new()),
                resume_requests: Mutex::new(Vec::new()),
            })
        }

        fn destination(observed_at_ms: i64) -> Arc<Self> {
            Arc::new(Self {
                node_id: "dest-node".to_string(),
                observe_status: proto::ObserveVmCoreStateStatus::Absent as i32,
                observe_version: 0,
                observe_power: String::new(),
                observed_at_ms,
                cancel_cancelled: true,
                cancel_outcome: "cancelled".to_string(),
                cancel_grpc_code: Mutex::new(None),
                operation_status: Mutex::new(FakeOperationStatus::Unimplemented),
                operation_status_on_cancel: Mutex::new(None),
                cancel_requests: Mutex::new(Vec::new()),
                status_requests: Mutex::new(Vec::new()),
                observe_requests: Mutex::new(Vec::new()),
                resume_requests: Mutex::new(Vec::new()),
            })
        }
    }

    fn set_fake_operation_status(state: &FakeCoreNodeState, status: FakeOperationStatus) {
        *state
            .operation_status
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = status;
    }

    fn set_fake_cancel_grpc_code(state: &FakeCoreNodeState, code: Option<tonic::Code>) {
        *state
            .cancel_grpc_code
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = code;
    }

    fn set_fake_operation_status_on_cancel(state: &FakeCoreNodeState, status: FakeOperationStatus) {
        *state
            .operation_status_on_cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(status);
    }

    fn core_status_requests(state: &FakeCoreNodeState) -> Vec<proto::GetOperationStatusRequest> {
        state
            .status_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Build a schema-valid Core migration observation response bound to a
    /// seeded Core row (`seed_core_migration`): generation 9000, placement 7,
    /// handoff epoch 8, VM `vm-{id}`, external operation `op-{id}`.
    fn fake_core_migration_response(
        migration_id: &str,
        role: proto::MigrationRole,
        local_phase: &str,
        send_invoked_at: &str,
        receiver_ready_at: &str,
    ) -> proto::GetOperationStatusResponse {
        let ids = core_operation_ids(migration_id).expect("derive deterministic operation ids");
        let operation_id = format!("op-{migration_id}");
        let vm_id = format!("vm-{migration_id}");
        let (node_id, peer_node_id, kind, core_operation_id) = match role {
            proto::MigrationRole::Source => (
                "source-node",
                "dest-node",
                proto::CoreOperationKind::MigrateVmSource,
                ids.source.as_str(),
            ),
            proto::MigrationRole::Destination => (
                "dest-node",
                "source-node",
                proto::CoreOperationKind::MigrateVmDestination,
                ids.destination.as_str(),
            ),
            proto::MigrationRole::Unspecified => panic!("unspecified role is not a valid seed"),
        };
        proto::GetOperationStatusResponse {
            result: Some(proto::ResultMeta {
                operation_id: operation_id.clone(),
                status: chv_common::ACK_STATUS_OK.to_string(),
                node_observed_generation: String::new(),
                error_code: String::new(),
                human_summary: "observed".to_string(),
                receiver_url: String::new(),
            }),
            node_id: node_id.to_string(),
            operation: Some(proto::CoreOperationObservation {
                state: proto::CoreOperationState::Running as i32,
                core_operation_id: core_operation_id.to_string(),
                external_operation_id: operation_id,
                kind: kind as i32,
                subject_id: vm_id.clone(),
                generation: 9000,
                error_code: String::new(),
                error_message: String::new(),
                recovery_assessment: String::new(),
            }),
            migration: Some(proto::MigrationObservation {
                state: proto::MigrationObservationState::Available as i32,
                migration_id: migration_id.to_string(),
                role: role as i32,
                core_operation_id: core_operation_id.to_string(),
                vm_id,
                peer_node_id: peer_node_id.to_string(),
                placement_generation: 7,
                handoff_epoch: 8,
                local_phase: local_phase.to_string(),
                active: true,
                terminal: false,
                intent_recorded_at: String::new(),
                intent_cleared_at: String::new(),
                intent_clear_reason: String::new(),
                send_invoked_at: send_invoked_at.to_string(),
                receiver_ready_at: receiver_ready_at.to_string(),
                receive_started_at: String::new(),
                receive_completed_at: String::new(),
                cutover_observed_at: String::new(),
                activation_observed_at: String::new(),
                activated_at: String::new(),
                refusal_code: String::new(),
                refusal_reason: String::new(),
                resolution_note: String::new(),
                resolution_completed: false,
                resolution_recorded_at: String::new(),
                terminal_at: String::new(),
                unresolved_source_intent: false,
                cancellations: Vec::new(),
                start_fence: None,
            }),
        }
    }

    struct FakeCoreAgent {
        state: Arc<FakeCoreNodeState>,
    }

    #[tonic::async_trait]
    impl proto::migration_control_service_server::MigrationControlService for FakeCoreAgent {
        async fn cancel_migration(
            &self,
            req: tonic::Request<proto::CancelMigrationRequest>,
        ) -> Result<tonic::Response<proto::CancelMigrationResponse>, tonic::Status> {
            let inner = req.into_inner();
            self.state
                .cancel_requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(inner);
            if let Some(next) = self
                .state
                .operation_status_on_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                set_fake_operation_status(&self.state, next);
            }
            let cancel_grpc_code = *self
                .state
                .cancel_grpc_code
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(code) = cancel_grpc_code {
                return Err(tonic::Status::new(code, "configured cancel failure"));
            }
            Ok(tonic::Response::new(proto::CancelMigrationResponse {
                cancelled: self.state.cancel_cancelled,
                outcome: self.state.cancel_outcome.clone(),
            }))
        }
    }

    macro_rules! mock_core_reaper_agent_impl {
        ($($stub:ident($request:ty)),* $(,)?) => {
            #[tonic::async_trait]
            impl proto::lifecycle_service_server::LifecycleService for FakeCoreAgent {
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
                    request: tonic::Request<proto::GetOperationStatusRequest>,
                ) -> Result<tonic::Response<proto::GetOperationStatusResponse>, tonic::Status>
                {
                    let inner = request.into_inner();
                    self.state
                        .status_requests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(inner);
                    let status = self
                        .state
                        .operation_status
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    match status {
                        FakeOperationStatus::Unimplemented => {
                            Err(tonic::Status::unimplemented("not exercised by this test"))
                        }
                        FakeOperationStatus::Response(response) => {
                            Ok(tonic::Response::new(*response))
                        }
                    }
                }

                async fn observe_vm_core_state(
                    &self,
                    request: tonic::Request<proto::ObserveVmCoreStateRequest>,
                ) -> Result<tonic::Response<proto::ObserveVmCoreStateResponse>, tonic::Status>
                {
                    let inner = request.into_inner();
                    self.state
                        .observe_requests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(inner.clone());
                    let operation_id = inner
                        .meta
                        .as_ref()
                        .map(|meta| meta.operation_id.clone())
                        .unwrap_or_default();
                    Ok(tonic::Response::new(proto::ObserveVmCoreStateResponse {
                        meta: Some(proto::ResultMeta {
                            operation_id,
                            status: chv_common::ACK_STATUS_OK.to_string(),
                            node_observed_generation: self.state.observe_version.to_string(),
                            error_code: String::new(),
                            human_summary: "observed".to_string(),
                            receiver_url: String::new(),
                        }),
                        node_id: self.state.node_id.clone(),
                        vm_id: inner.vm_id,
                        status: self.state.observe_status,
                        resource_version: self.state.observe_version,
                        requested_power_state: self.state.observe_power.clone(),
                        observed_power_state: self.state.observe_power.clone(),
                        observed_at_ms: self.state.observed_at_ms,
                        staging_migration_id: inner.staging_migration_id,
                        staging_operation_id: inner.staging_operation_id,
                        staging_role: inner.staging_role,
                        source_migration_id: String::new(),
                        source_operation_id: String::new(),
                        source_role: proto::MigrationRole::Unspecified as i32,
                    }))
                }

                async fn resume_vm(
                    &self,
                    request: tonic::Request<proto::ResumeVmRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    self.state
                        .resume_requests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(request.into_inner());
                    Err(tonic::Status::failed_precondition(
                        "legacy resume_vm must never be called for a Core reaper path",
                    ))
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
                    _request: tonic::Request<proto::CommitVolumeMigrationRequest>,
                ) -> Result<
                    tonic::Response<proto::CommitVolumeMigrationResponse>,
                    tonic::Status,
                > {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn cancel_volume_migration(
                    &self,
                    _request: tonic::Request<proto::CancelVolumeMigrationRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn close_volume_migration(
                    &self,
                    _request: tonic::Request<proto::CloseVolumeMigrationRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn destroy_volume_migration(
                    &self,
                    _request: tonic::Request<proto::DestroyVolumeMigrationRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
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

    mock_core_reaper_agent_impl!(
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

    fn spawn_core_node_agent(
        socket: &std::path::Path,
        state: Arc<FakeCoreNodeState>,
    ) -> tokio::task::JoinHandle<()> {
        let listener = tokio::net::UnixListener::bind(socket).expect("bind fake Core agent");
        let incoming = UnixListenerStream::new(listener);
        tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(
                    proto::lifecycle_service_server::LifecycleServiceServer::new(FakeCoreAgent {
                        state: state.clone(),
                    }),
                )
                .add_service(
                    proto::migration_control_service_server::MigrationControlServiceServer::new(
                        FakeCoreAgent { state },
                    ),
                )
                .serve_with_incoming(incoming)
                .await;
        })
    }

    fn core_cancel_requests(state: &FakeCoreNodeState) -> Vec<proto::CancelMigrationRequest> {
        state
            .cancel_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn core_observe_requests(state: &FakeCoreNodeState) -> Vec<proto::ObserveVmCoreStateRequest> {
        state
            .observe_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn core_resume_requests(state: &FakeCoreNodeState) -> Vec<proto::ResumeVmRequest> {
        state
            .resume_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    async fn seed_core_migration(
        pool: &StorePool,
        id: &str,
        phase: &str,
        started_offset_secs: i64,
        updated_offset_secs: i64,
    ) {
        let vm_id = format!("vm-{id}");
        let operation_id = format!("op-{id}");
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(&vm_id)
            .bind(&vm_id)
            .execute(pool)
            .await
            .expect("insert vm");
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, desired_generation, requested_at)
               VALUES (?, ?, 'vm', ?, 'Migrate', 'Running', 9000,
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .bind(&operation_id)
        .bind(format!("idem-{id}"))
        .bind(&vm_id)
        .execute(pool)
        .await
        .expect("insert operation");
        for node in ["source-node", "dest-node"] {
            sqlx::query(
                "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)",
            )
            .bind(node)
            .bind(node)
            .bind(node)
            .execute(pool)
            .await
            .expect("seed node row");
        }
        let ids = core_operation_ids(id).expect("derive deterministic Core operation ids");
        let observed_at_ms = chv_common::now_unix_ms();
        MigrationRepository::new(pool.clone())
            .create_core_migration(&chv_controlplane_store::NewCoreMigration {
                migration_id: id,
                operation_id: &operation_id,
                vm_id: &vm_id,
                source_node_id: "source-node",
                destination_node_id: "dest-node",
                source_expected_vm_version: 11,
                destination_expected_vm_version: 1,
                placement_generation: 7,
                handoff_epoch: 8,
                source_core_operation_id: &ids.source,
                destination_core_operation_id: &ids.destination,
                cancel_source_core_operation_id: &ids.cancel_source,
                cancel_destination_core_operation_id: &ids.cancel_destination,
                source_observed_at_ms: observed_at_ms,
                destination_observed_at_ms: observed_at_ms,
                preflight_report_json: None,
            })
            .await
            .expect("create Core migration row");
        sqlx::query(
            r#"UPDATE migrations
                  SET phase = ?,
                      started_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?),
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?)
                WHERE migration_id = ?"#,
        )
        .bind(phase)
        .bind(format!("{started_offset_secs} seconds"))
        .bind(format!("{updated_offset_secs} seconds"))
        .bind(id)
        .execute(pool)
        .await
        .expect("age Core migration row");
    }

    /// Seed a raw out-of-contract persisted lane row. The fence immutability
    /// trigger blocks an UPDATE, so insert directly while bypassing CHECK
    /// constraints (SQLite keeps CHECKs enabled by default).
    async fn seed_raw_unknown_lane_migration(
        pool: &StorePool,
        id: &str,
        phase: &str,
        started_offset_secs: i64,
        updated_offset_secs: i64,
    ) {
        seed_migration(pool, id, phase, started_offset_secs, updated_offset_secs).await;
        sqlx::query("DELETE FROM migrations WHERE migration_id = ?")
            .bind(id)
            .execute(pool)
            .await
            .expect("remove seeded migration row");
        let mut conn = pool.acquire().await.expect("acquire SQLite connection");
        sqlx::query("PRAGMA ignore_check_constraints = ON")
            .execute(&mut *conn)
            .await
            .expect("disable CHECK constraints for raw unknown-lane row");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, started_at, updated_at,
                    migration_lane, reaper_resume_state, reaper_stalled_secs)
               VALUES (?, ?, ?, 'source-node', 'dest-node', ?,
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?),
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?),
                       'mystery', 'pending', 100)"#,
        )
        .bind(id)
        .bind(format!("op-{id}"))
        .bind(format!("vm-{id}"))
        .bind(phase)
        .bind(format!("{started_offset_secs} seconds"))
        .bind(format!("{updated_offset_secs} seconds"))
        .execute(&mut *conn)
        .await
        .expect("insert raw unknown-lane migration row");
        sqlx::query("PRAGMA ignore_check_constraints = OFF")
            .execute(&mut *conn)
            .await
            .expect("restore CHECK constraints after raw unknown-lane row");
        drop(conn);
    }

    async fn seed_prepared_ticket(
        pool: &StorePool,
        volume_id: &str,
        vm_id: &str,
        operation_id: &str,
    ) -> chv_controlplane_types::domain::ResourceId {
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES (?, ?, 4096, 'nfs', 'raw', 1)",
        )
        .bind(volume_id)
        .bind(volume_id)
        .execute(pool)
        .await
        .expect("insert volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, attached_vm_id) \
             VALUES (?, 1, ?)",
        )
        .bind(volume_id)
        .bind(vm_id)
        .execute(pool)
        .await
        .expect("attach volume");
        let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        let source = chv_controlplane_types::domain::NodeId::new("source-node").unwrap();
        let dest = chv_controlplane_types::domain::NodeId::new("dest-node").unwrap();
        let volume = chv_controlplane_types::domain::ResourceId::new(volume_id).unwrap();
        repo.acquire(
            &volume,
            &source,
            operation_id,
            chv_controlplane_store::LeasePurpose::Write,
            chv_common::now_unix_ms(),
        )
        .await
        .expect("source lease");
        repo.prepare_handoff_batch(
            std::slice::from_ref(&volume),
            &dest,
            operation_id,
            chv_common::now_unix_ms(),
        )
        .await
        .expect("prepare destination ticket");
        volume
    }

    fn core_destination_handoff_owner(migration_id: &str) -> String {
        crate::migration_core::core_operation_ids(migration_id)
            .expect("derive deterministic Core operation ids")
            .destination
    }

    #[tokio::test]
    async fn core_pre_send_reap_cleans_up_and_confirms_cancel_from_observation() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-presend";
        seed_core_migration(&pool, id, "Prepared", -10_800, -3_600).await;
        let operation_id = format!("op-{id}");
        let vm_id = format!("vm-{id}");
        let handoff_owner = core_destination_handoff_owner(id);
        let volume = seed_prepared_ticket(&pool, "vol-core-presend", &vm_id, &handoff_owner).await;

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = FakeCoreNodeState::destination(observed_ms);

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .reap_stuck_migrations()
            .await
            .expect("Core pre-send reap succeeds");

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "RolledBack");
        assert_eq!(record.reaper_resume_state.as_deref(), Some("blocked"));
        assert_eq!(record.agent_cancel_pending, 0);
        assert_eq!(record.core_cleanup_pending, 0);
        assert_eq!(record.core_cleanup_error, None);
        assert_eq!(record.core_cancel_state, "confirmed");
        let expected_observed_at = observed_ms_to_rfc3339(observed_ms).expect("format timestamp");
        assert_eq!(
            record.core_cancel_observed_at.as_deref(),
            Some(expected_observed_at.as_str())
        );
        assert!(record
            .error_message
            .as_deref()
            .is_some_and(|message| message.starts_with("MIGRATION_STALLED:")));

        let (status, error_code, error_message): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, error_code, error_message FROM operations WHERE operation_id = ?",
            )
            .bind(&operation_id)
            .fetch_one(&pool)
            .await
            .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_STALLED"));
        assert!(error_message
            .as_deref()
            .is_some_and(|message| message.contains("without resuming the source")));

        let lease = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert!(lease.handoff_destination_node_id.is_none());

        let source_cancels = core_cancel_requests(&source_state);
        assert_eq!(source_cancels.len(), 1);
        assert_eq!(source_cancels[0].node_id, "source-node");
        assert_eq!(source_cancels[0].operation_id, operation_id);
        assert_eq!(
            source_cancels[0]
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.as_str()),
            Some(operation_id.as_str())
        );
        assert_eq!(source_cancels[0].migration_id, id);
        assert_eq!(source_cancels[0].vm_id, vm_id);
        assert_eq!(
            source_cancels[0].target_role,
            proto::MigrationRole::Source as i32
        );
        assert_eq!(source_cancels[0].expected_placement_generation, 7);
        assert_eq!(
            source_cancels[0]
                .meta
                .as_ref()
                .map(|meta| meta.desired_state_version.as_str()),
            Some("9000"),
            "reaper cancel metadata carries the migration global generation, not placement generation"
        );
        assert_eq!(source_cancels[0].handoff_epoch, 8);
        assert_eq!(source_cancels[0].expected_vm_version, 11);

        let dest_cancels = core_cancel_requests(&dest_state);
        assert_eq!(dest_cancels.len(), 1);
        assert_eq!(dest_cancels[0].node_id, "dest-node");
        assert_eq!(dest_cancels[0].operation_id, operation_id);
        assert_eq!(dest_cancels[0].migration_id, id);
        assert_eq!(dest_cancels[0].vm_id, vm_id);
        assert_eq!(
            dest_cancels[0].target_role,
            proto::MigrationRole::Destination as i32
        );
        assert_eq!(dest_cancels[0].expected_placement_generation, 7);
        assert_eq!(
            dest_cancels[0]
                .meta
                .as_ref()
                .map(|meta| meta.desired_state_version.as_str()),
            Some("9000"),
            "reaper cancel metadata carries the migration global generation, not placement generation"
        );
        assert_eq!(dest_cancels[0].handoff_epoch, 8);
        assert_eq!(dest_cancels[0].expected_vm_version, 1);

        assert_eq!(core_observe_requests(&source_state).len(), 1);
        assert_eq!(core_observe_requests(&dest_state).len(), 1);
        assert!(core_resume_requests(&source_state).is_empty());
        assert!(core_resume_requests(&dest_state).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_pre_send_reap_accepts_not_tracked_destination_and_retry_is_noop() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-presend-not-tracked";
        seed_core_migration(&pool, id, "Prepared", -10_800, -3_600).await;
        let operation_id = format!("op-{id}");
        let vm_id = format!("vm-{id}");
        let volume = seed_prepared_ticket(
            &pool,
            "vol-core-presend-not-tracked",
            &vm_id,
            &core_destination_handoff_owner(id),
        )
        .await;

        let observed_ms = chv_common::now_unix_ms();
        let source_state = Arc::new(FakeCoreNodeState {
            node_id: "source-node".to_string(),
            observe_status: proto::ObserveVmCoreStateStatus::Found as i32,
            observe_version: 11,
            observe_power: "running".to_string(),
            observed_at_ms: observed_ms,
            cancel_cancelled: false,
            cancel_outcome: "not_tracked".to_string(),
            cancel_grpc_code: Mutex::new(None),
            operation_status: Mutex::new(FakeOperationStatus::Unimplemented),
            operation_status_on_cancel: Mutex::new(None),
            status_requests: Mutex::new(Vec::new()),
            cancel_requests: Mutex::new(Vec::new()),
            observe_requests: Mutex::new(Vec::new()),
            resume_requests: Mutex::new(Vec::new()),
        });
        let dest_state = Arc::new(FakeCoreNodeState {
            node_id: "dest-node".to_string(),
            observe_status: proto::ObserveVmCoreStateStatus::Absent as i32,
            observe_version: 0,
            observe_power: String::new(),
            observed_at_ms: observed_ms,
            cancel_cancelled: false,
            cancel_outcome: "not_tracked".to_string(),
            cancel_grpc_code: Mutex::new(None),
            operation_status: Mutex::new(FakeOperationStatus::Unimplemented),
            operation_status_on_cancel: Mutex::new(None),
            status_requests: Mutex::new(Vec::new()),
            cancel_requests: Mutex::new(Vec::new()),
            observe_requests: Mutex::new(Vec::new()),
            resume_requests: Mutex::new(Vec::new()),
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .reap_stuck_migrations()
            .await
            .expect("destination-absent not_tracked cleanup must converge");

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "RolledBack");
        assert_eq!(record.core_cleanup_pending, 0);
        assert_eq!(record.core_cleanup_error, None);
        assert_eq!(record.core_cancel_state, "confirmed");
        let expected_observed_at = observed_ms_to_rfc3339(observed_ms).expect("format timestamp");
        assert_eq!(
            record.core_cancel_observed_at.as_deref(),
            Some(expected_observed_at.as_str())
        );
        assert_eq!(core_cancel_requests(&source_state).len(), 1);
        assert_eq!(core_cancel_requests(&dest_state).len(), 1);
        assert_eq!(core_observe_requests(&source_state).len(), 1);
        assert_eq!(core_observe_requests(&dest_state).len(), 1);
        assert_eq!(
            core_cancel_requests(&source_state)[0].operation_id,
            operation_id
        );
        assert_eq!(
            core_cancel_requests(&dest_state)[0].operation_id,
            operation_id
        );
        assert_eq!(
            core_observe_requests(&source_state)[0]
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.as_str()),
            Some(operation_id.as_str()),
            "observation metadata keeps the CP row operation id"
        );
        let lease = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert!(lease.handoff_destination_node_id.is_none());
        let released_at = lease.handoff_released_unix_ms;

        // Restart/retry after convergence is a no-op: terminal rows are not
        // re-cleaned and no further cancel/observe RPCs are issued.
        reaper
            .reap_stuck_migrations()
            .await
            .expect("second reap after convergence");
        reaper
            .drain_pending_core_cleanup()
            .await
            .expect("cleanup drain after convergence");
        let record_after = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record_after.phase, "RolledBack");
        assert_eq!(record_after.core_cancel_state, "confirmed");
        assert_eq!(record_after.core_cleanup_pending, 0);
        assert_eq!(core_cancel_requests(&source_state).len(), 1);
        assert_eq!(core_cancel_requests(&dest_state).len(), 1);
        assert_eq!(core_observe_requests(&source_state).len(), 1);
        assert_eq!(core_observe_requests(&dest_state).len(), 1);
        let lease_after = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(lease_after.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease_after.handoff_released_unix_ms, released_at);
        assert!(core_resume_requests(&source_state).is_empty());
        assert!(core_resume_requests(&dest_state).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_pre_send_cleanup_detects_pre_fix_cp_owned_ticket_and_fails_closed() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-pre-fix-owner";
        seed_core_migration(&pool, id, "Prepared", -10_800, -3_600).await;
        let operation_id = format!("op-{id}");
        let vm_id = format!("vm-{id}");
        // Pre-fix CP prepared the ticket under the control-plane operation id,
        // not the canonical deterministic Core destination owner. Advance the
        // source lease to epoch 7 so the prepared ticket carries the durable
        // Core handoff epoch 8.
        let volume_id = "vol-core-pre-fix-owner";
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES (?, ?, 4096, 'nfs', 'raw', 1)",
        )
        .bind(volume_id)
        .bind(volume_id)
        .execute(&pool)
        .await
        .expect("insert volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, attached_vm_id) \
             VALUES (?, 1, ?)",
        )
        .bind(volume_id)
        .bind(&vm_id)
        .execute(&pool)
        .await
        .expect("attach volume");
        let lease_repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        let volume = chv_controlplane_types::domain::ResourceId::new(volume_id).unwrap();
        let source_node = chv_controlplane_types::domain::NodeId::new("source-node").unwrap();
        let dest_node = chv_controlplane_types::domain::NodeId::new("dest-node").unwrap();
        for epoch in 1..=7u64 {
            let lease = lease_repo
                .acquire(
                    &volume,
                    &source_node,
                    &format!("seed-pre-fix-source-{epoch}"),
                    chv_controlplane_store::LeasePurpose::Write,
                    chv_common::now_unix_ms(),
                )
                .await
                .expect("source lease");
            assert_eq!(lease.epoch, epoch);
            if epoch < 7 {
                lease_repo
                    .release(
                        &volume,
                        &source_node,
                        epoch,
                        chv_common::now_unix_ms(),
                        "advance pre-fix test source epoch",
                    )
                    .await
                    .expect("release source lease");
            }
        }
        lease_repo
            .prepare_handoff_batch(
                std::slice::from_ref(&volume),
                &dest_node,
                &operation_id,
                chv_common::now_unix_ms(),
            )
            .await
            .expect("prepare pre-fix ticket");

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = FakeCoreNodeState::destination(observed_ms);
        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .reap_stuck_migrations()
            .await
            .expect("pre-fix owner cleanup parks fail-closed");

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "NeedsAttention");
        assert_eq!(record.core_cleanup_pending, 1);
        assert_eq!(record.core_cancel_state, "needs_attention");
        assert_eq!(record.core_cancel_observed_at, None);
        let cleanup_error = record
            .core_cleanup_error
            .as_deref()
            .expect("manual-disposition cleanup error");
        assert!(
            cleanup_error.contains("manual disposition required")
                && cleanup_error.contains(&operation_id),
            "{cleanup_error}"
        );
        let lease = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "pre-fix CP-owned ticket must not be released or adopted"
        );
        assert_eq!(
            lease.handoff_operation_id.as_deref(),
            Some(operation_id.as_str())
        );
        assert_eq!(lease.handoff_released_unix_ms, None);
        // The cleanup fails after the cancel RPCs but before observations.
        let source_cancels = core_cancel_requests(&source_state);
        let dest_cancels = core_cancel_requests(&dest_state);
        assert_eq!(source_cancels.len(), 1);
        assert_eq!(dest_cancels.len(), 1);
        assert_eq!(source_cancels[0].expected_vm_version, 11);
        assert_eq!(dest_cancels[0].expected_vm_version, 1);
        assert!(core_observe_requests(&source_state).is_empty());
        assert!(core_observe_requests(&dest_state).is_empty());
        assert!(core_resume_requests(&source_state).is_empty());
        assert!(core_resume_requests(&dest_state).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_pre_send_cleanup_detects_pre_fix_cp_owned_ticket_with_mismatched_destination_and_epoch(
    ) {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-pre-fix-owner-mismatch";
        seed_core_migration(&pool, id, "Prepared", -10_800, -3_600).await;
        let operation_id = format!("op-{id}");
        let vm_id = format!("vm-{id}");
        let volume_id = "vol-core-pre-fix-owner-mismatch";
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES (?, ?, 4096, 'nfs', 'raw', 1)",
        )
        .bind(volume_id)
        .bind(volume_id)
        .execute(&pool)
        .await
        .expect("insert volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, attached_vm_id) \
             VALUES (?, 1, ?)",
        )
        .bind(volume_id)
        .bind(&vm_id)
        .execute(&pool)
        .await
        .expect("attach volume");
        let lease_repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        let volume = chv_controlplane_types::domain::ResourceId::new(volume_id).unwrap();
        let source_node = chv_controlplane_types::domain::NodeId::new("source-node").unwrap();
        let dest_node = chv_controlplane_types::domain::NodeId::new("dest-node").unwrap();
        lease_repo
            .acquire(
                &volume,
                &source_node,
                "seed-pre-fix-mismatch-source",
                chv_controlplane_store::LeasePurpose::Write,
                chv_common::now_unix_ms(),
            )
            .await
            .expect("source lease");
        lease_repo
            .prepare_handoff_batch(
                std::slice::from_ref(&volume),
                &dest_node,
                &operation_id,
                chv_common::now_unix_ms(),
            )
            .await
            .expect("prepare pre-fix ticket");
        // A pre-fix ticket can carry stale/mismatched destination or epoch
        // metadata. Ownership by the CP operation id alone must still make
        // cleanup fail closed rather than mask the live prepared ticket.
        sqlx::query(
            "UPDATE volume_lease SET handoff_destination_node_id = 'source-node', \
             handoff_epoch = 1 WHERE volume_id = ?",
        )
        .bind(volume_id)
        .execute(&pool)
        .await
        .expect("corrupt pre-fix ticket destination/epoch metadata");

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = FakeCoreNodeState::destination(observed_ms);
        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .reap_stuck_migrations()
            .await
            .expect("mismatched pre-fix owner cleanup parks fail-closed");

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "NeedsAttention");
        assert_eq!(record.core_cleanup_pending, 1);
        assert_eq!(record.core_cancel_state, "needs_attention");
        assert_eq!(record.core_cancel_observed_at, None);
        let cleanup_error = record
            .core_cleanup_error
            .as_deref()
            .expect("manual-disposition cleanup error");
        assert!(
            cleanup_error.contains("manual disposition required")
                && cleanup_error.contains(&operation_id),
            "{cleanup_error}"
        );
        let lease = lease_repo
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "mismatched pre-fix CP-owned ticket must remain untouched"
        );
        assert_eq!(
            lease.handoff_operation_id.as_deref(),
            Some(operation_id.as_str())
        );
        assert_eq!(
            lease
                .handoff_destination_node_id
                .as_ref()
                .map(|node| node.as_str()),
            Some("source-node")
        );
        assert_eq!(lease.handoff_epoch, Some(1));
        assert_eq!(lease.handoff_released_unix_ms, None);
        assert!(core_observe_requests(&source_state).is_empty());
        assert!(core_observe_requests(&dest_state).is_empty());
        assert!(core_resume_requests(&source_state).is_empty());
        assert!(core_resume_requests(&dest_state).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_pre_send_cleanup_failure_parks_needs_attention_without_cancel_confirmation() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-cleanup-fail";
        seed_core_migration(&pool, id, "Prepared", -10_800, -3_600).await;
        let operation_id = format!("op-{id}");
        let vm_id = format!("vm-{id}");
        let handoff_owner = core_destination_handoff_owner(id);
        let _volume =
            seed_prepared_ticket(&pool, "vol-core-cleanup-fail", &vm_id, &handoff_owner).await;

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = Arc::new(FakeCoreNodeState {
            node_id: "dest-node".to_string(),
            observe_status: proto::ObserveVmCoreStateStatus::Found as i32,
            observe_version: 5,
            observe_power: "running".to_string(),
            observed_at_ms: observed_ms,
            cancel_cancelled: true,
            cancel_outcome: "cancelled".to_string(),
            cancel_grpc_code: Mutex::new(None),
            operation_status: Mutex::new(FakeOperationStatus::Unimplemented),
            operation_status_on_cancel: Mutex::new(None),
            status_requests: Mutex::new(Vec::new()),
            cancel_requests: Mutex::new(Vec::new()),
            observe_requests: Mutex::new(Vec::new()),
            resume_requests: Mutex::new(Vec::new()),
        });

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .reap_stuck_migrations()
            .await
            .expect("Core cleanup-failure reap succeeds");

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "NeedsAttention");
        assert_eq!(record.reaper_resume_state.as_deref(), Some("blocked"));
        assert_eq!(record.core_cleanup_pending, 1);
        assert!(record.core_cleanup_error.as_deref().is_some_and(
            |error| error.contains("destination staging/tombstone observation rejected")
        ));
        assert_eq!(record.core_cancel_state, "needs_attention");
        assert_eq!(record.core_cancel_observed_at, None);
        assert!(record
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("pre-send cleanup failed")));

        // Both cancel RPCs acknowledged, but an acknowledgement alone is not
        // cleanup proof: the rejected destination observation parks the row
        // and never claims cancellation confirmation.
        assert_eq!(core_cancel_requests(&source_state).len(), 1);
        assert_eq!(core_cancel_requests(&dest_state).len(), 1);
        assert_eq!(core_observe_requests(&dest_state).len(), 1);
        assert!(core_observe_requests(&source_state).is_empty());
        assert!(core_resume_requests(&source_state).is_empty());
        assert!(core_resume_requests(&dest_state).is_empty());

        let (status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_STALLED"));
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_pre_send_reap_cancel_refusal_parks_without_confirmation() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-cancel-refusal";
        seed_core_migration(&pool, id, "Prepared", -10_800, -3_600).await;
        let vm_id = format!("vm-{id}");
        let volume = seed_prepared_ticket(
            &pool,
            "vol-core-cancel-refusal",
            &vm_id,
            &core_destination_handoff_owner(id),
        )
        .await;

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = Arc::new(FakeCoreNodeState {
            node_id: "dest-node".to_string(),
            observe_status: proto::ObserveVmCoreStateStatus::Absent as i32,
            observe_version: 0,
            observe_power: String::new(),
            observed_at_ms: observed_ms,
            cancel_cancelled: false,
            cancel_outcome: "failed".to_string(),
            cancel_grpc_code: Mutex::new(None),
            operation_status: Mutex::new(FakeOperationStatus::Unimplemented),
            operation_status_on_cancel: Mutex::new(None),
            status_requests: Mutex::new(Vec::new()),
            cancel_requests: Mutex::new(Vec::new()),
            observe_requests: Mutex::new(Vec::new()),
            resume_requests: Mutex::new(Vec::new()),
        });

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .reap_stuck_migrations()
            .await
            .expect("cancel refusal parks without a false cleanup convergence error");

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "NeedsAttention");
        assert_eq!(record.core_cleanup_pending, 1);
        assert_eq!(record.core_cancel_state, "needs_attention");
        assert_eq!(record.core_cancel_observed_at, None);
        assert!(record
            .core_cleanup_error
            .as_deref()
            .is_some_and(|error| error.contains("inconsistent/unknown outcome")));
        assert!(record
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("pre-send cleanup failed")));
        let lease = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared
        );
        assert_eq!(lease.handoff_released_unix_ms, None);
        let source_cancels = core_cancel_requests(&source_state);
        let dest_cancels = core_cancel_requests(&dest_state);
        assert_eq!(source_cancels.len(), 1);
        assert_eq!(dest_cancels.len(), 1);
        assert_eq!(source_cancels[0].expected_vm_version, 11);
        assert_eq!(dest_cancels[0].expected_vm_version, 1);
        assert!(core_observe_requests(&source_state).is_empty());
        assert!(core_observe_requests(&dest_state).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_post_send_or_cutover_stall_parks_needs_attention_without_cleanup() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = FakeCoreNodeState::destination(observed_ms);

        let cases = [
            ("core-send-stall", "Transferring"),
            ("core-receiver-stall", "Prepared"),
            ("core-cutover-stall", "Cutover"),
            ("core-activating-stall", "Activating"),
            ("core-cutover-phase-only", "Cutover"),
            ("core-activating-phase-only", "Activating"),
        ];
        for (id, phase) in cases {
            seed_core_migration(&pool, id, phase, -10_800, -3_600).await;
            seed_prepared_ticket(
                &pool,
                &format!("vol-{id}"),
                &format!("vm-{id}"),
                &core_destination_handoff_owner(id),
            )
            .await;
        }
        sqlx::query(
            "UPDATE migrations SET send_invoked_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
             WHERE migration_id = 'core-send-stall'",
        )
        .execute(&pool)
        .await
        .expect("mark source send");
        sqlx::query(
            "UPDATE migrations SET destination_receiver_ready_at = \
                 strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
             WHERE migration_id = 'core-receiver-stall'",
        )
        .execute(&pool)
        .await
        .expect("mark receiver ready");
        sqlx::query(
            "UPDATE migrations SET send_invoked_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), \
                 cutover_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
             WHERE migration_id = 'core-cutover-stall'",
        )
        .execute(&pool)
        .await
        .expect("mark cutover");
        sqlx::query(
            "UPDATE migrations SET send_invoked_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), \
                 destination_activation_observed_at = \
                     strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
             WHERE migration_id = 'core-activating-stall'",
        )
        .execute(&pool)
        .await
        .expect("mark activation observation without promotion");

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .reap_stuck_migrations()
            .await
            .expect("Core post-send reap succeeds");

        let lease_repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        for (id, _) in cases {
            let record = MigrationRepository::new(pool.clone())
                .get(id)
                .await
                .expect("read Core migration")
                .expect("Core migration exists");
            assert_eq!(record.phase, "NeedsAttention", "{id}");
            assert_ne!(record.phase, "Completed", "{id}");
            assert_eq!(
                record.reaper_resume_state.as_deref(),
                Some("blocked"),
                "{id}"
            );
            assert_eq!(record.agent_cancel_pending, 0, "{id}");
            assert_eq!(record.core_cleanup_pending, 0, "{id}");
            assert_eq!(record.core_cleanup_error, None, "{id}");
            assert_eq!(record.core_cancel_state, "needs_attention", "{id}");
            assert_eq!(record.core_cancel_observed_at, None, "{id}");
            assert_eq!(record.destination_promoted_at, None, "{id}");
            assert!(
                record
                    .error_message
                    .as_deref()
                    .is_some_and(|message| message.contains("MIGRATION_CUTOVER_UNKNOWN")),
                "{id}: {:?}",
                record.error_message
            );
            let (status, error_code): (String, Option<String>) =
                sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                    .bind(format!("op-{id}"))
                    .fetch_one(&pool)
                    .await
                    .expect("read operation");
            assert_eq!(status, "Failed", "{id}");
            assert_eq!(
                error_code.as_deref(),
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "{id}"
            );

            let volume_id = format!("vol-{id}");
            let volume = chv_controlplane_types::domain::ResourceId::new(&volume_id).unwrap();
            let lease = lease_repo
                .get(&volume)
                .await
                .expect("read lease")
                .expect("lease exists");
            assert_eq!(
                lease.state,
                chv_controlplane_store::LeaseState::HandoffPrepared,
                "{id}: post-send cleanup must not release the ticket"
            );
            assert!(lease.handoff_destination_node_id.is_some(), "{id}");
        }

        assert!(core_cancel_requests(&source_state).is_empty());
        assert!(core_cancel_requests(&dest_state).is_empty());
        assert!(core_observe_requests(&source_state).is_empty());
        assert!(core_observe_requests(&dest_state).is_empty());
        assert!(core_resume_requests(&source_state).is_empty());
        assert!(core_resume_requests(&dest_state).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn unknown_lane_fails_closed_without_any_mutation_and_never_resumes() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_raw_unknown_lane_migration(&pool, "unknown-lane", "Transferring", -10_800, -3_600)
            .await;
        let _volume = seed_prepared_ticket(
            &pool,
            "vol-unknown-lane",
            "vm-unknown-lane",
            "op-unknown-lane",
        )
        .await;
        let before = MigrationRepository::new(pool.clone())
            .get("unknown-lane")
            .await
            .expect("read unknown-lane row before reap")
            .expect("unknown-lane row exists");

        let reaper = test_reaper(pool.clone(), 60);
        assert!(
            reaper
                .pending_resumes()
                .await
                .expect("pending resumes query")
                .is_empty(),
            "unknown-lane rows never enter the legacy resume queue"
        );
        reaper
            .reap_stuck_migrations()
            .await
            .expect("unknown lane is skipped safely");

        let record = MigrationRepository::new(pool.clone())
            .get("unknown-lane")
            .await
            .expect("read unknown lane row")
            .expect("row exists");
        assert_eq!(record.phase, "Transferring");
        assert_eq!(record.updated_at, before.updated_at);
        assert_eq!(record.error_message, before.error_message);
        assert_eq!(record.completed_at, before.completed_at);
        assert_eq!(record.reaper_resume_state, before.reaper_resume_state);
        assert_eq!(record.core_cleanup_pending, before.core_cleanup_pending);
        assert_eq!(record.core_cleanup_error, before.core_cleanup_error);
        assert_eq!(record.core_cancel_state, before.core_cancel_state);
        let status: String = sqlx::query_scalar(
            "SELECT status FROM operations WHERE operation_id = 'op-unknown-lane'",
        )
        .fetch_one(&pool)
        .await
        .expect("read operation status");
        assert_eq!(status, "Running");
        let volume = chv_controlplane_types::domain::ResourceId::new("vol-unknown-lane").unwrap();
        let lease = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "unknown lane must never trigger destructive cleanup"
        );

        let outcome = reaper
            .resume_source_vm(&stuck_row("unknown-lane"))
            .await
            .expect("unknown lane resume is a safe skip");
        assert_eq!(outcome, ResumeOutcome::SkippedUnknownLane);
    }

    #[tokio::test]
    async fn core_lane_never_enters_pending_resumes_or_legacy_resume() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-resume-gate";
        seed_core_migration(&pool, id, "Failed", -10_800, -3_600).await;
        sqlx::query(
            "UPDATE migrations SET reaper_resume_state = 'pending', \
                 reaper_stalled_secs = 3600 WHERE migration_id = ?",
        )
        .bind(id)
        .execute(&pool)
        .await
        .expect("force Core row into legacy resume-shaped state");

        let reaper = test_reaper(pool.clone(), 60);
        assert!(
            reaper
                .pending_resumes()
                .await
                .expect("pending resumes query")
                .is_empty(),
            "Core rows never enter the legacy pending-resume fallback query"
        );
        let outcome = reaper
            .resume_source_vm(&stuck_row(id))
            .await
            .expect("Core resume gate is a safe skip");
        assert_eq!(outcome, ResumeOutcome::SkippedCoreLane);

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "Failed");
        assert_eq!(record.reaper_resume_state.as_deref(), Some("pending"));
        assert_eq!(record.core_cancel_state, "none");
    }

    #[tokio::test]
    async fn core_pre_send_claim_and_finalize_reject_fresh_progress_without_mutation() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-presend-race";
        seed_core_migration(&pool, id, "Prepared", -10_800, -3_600).await;
        let reaper = test_reaper(pool.clone(), 60);
        assert!(reaper
            .claim_core_pre_send_cleanup(id)
            .await
            .expect("claim stale Core row"));
        sqlx::query(
            "UPDATE migrations SET updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
             WHERE migration_id = ?",
        )
        .bind(id)
        .execute(&pool)
        .await
        .expect("simulate fresh progress after claim");
        let before = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        let row = stuck_row(id);
        assert!(
            !reaper
                .finalize_core_pre_send_rollback(&row, id, "must not land")
                .await
                .expect("guarded finalize"),
            "fresh progress after the claim must win over the rollback write"
        );
        assert!(reaper
            .release_core_pre_send_cleanup_claim(id)
            .await
            .expect("release lost claim"));
        let after = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(after.phase, "Prepared");
        assert_eq!(after.updated_at, before.updated_at);
        assert_eq!(after.error_message, None);
        assert_eq!(after.completed_at, None);
        assert_eq!(after.core_cleanup_pending, 0);
        assert_eq!(after.core_cleanup_error, None);
        assert_eq!(after.core_cancel_state, "none");
        assert_eq!(after.reaper_resume_state, before.reaper_resume_state);
    }

    #[tokio::test]
    async fn legacy_pre_send_reap_behavior_is_unchanged() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_migration(&pool, "legacy-unchanged", "ConvergingDisk", -10_800, -3_600).await;

        let reaper = test_reaper(pool.clone(), 60);
        reaper
            .reap_stuck_migrations()
            .await
            .expect("legacy reap succeeds");

        let record = MigrationRepository::new(pool.clone())
            .get("legacy-unchanged")
            .await
            .expect("read legacy migration")
            .expect("legacy row exists");
        assert_eq!(record.migration_lane, "legacy");
        assert_eq!(record.phase, "Failed");
        assert_eq!(record.reaper_resume_state.as_deref(), Some("pending"));
        assert_eq!(record.agent_cancel_pending, 1);
        assert_eq!(record.core_cleanup_pending, 0);
        assert_eq!(record.core_cancel_state, "none");
        assert!(record
            .error_message
            .as_deref()
            .is_some_and(|message| message.starts_with("operation reaper: migration stalled")));
        let (status, error_code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations WHERE operation_id = 'op-legacy-unchanged'",
        )
        .fetch_one(&pool)
        .await
        .expect("read legacy operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_STALLED"));
    }

    #[tokio::test]
    async fn lane_aware_orphan_sweep_releases_legacy_only() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_migration(&pool, "legacy-terminal", "Failed", -10_800, -3_600).await;
        let legacy_volume = seed_prepared_ticket(
            &pool,
            "vol-legacy-orphan",
            "vm-legacy-terminal",
            "op-legacy-terminal",
        )
        .await;
        seed_core_migration(&pool, "core-terminal", "RolledBack", -10_800, -3_600).await;
        let core_volume = seed_prepared_ticket(
            &pool,
            "vol-core-orphan",
            "vm-core-terminal",
            &core_destination_handoff_owner("core-terminal"),
        )
        .await;
        seed_core_migration(&pool, "core-live", "Prepared", -10_800, -3_600).await;
        let core_live_volume = seed_prepared_ticket(
            &pool,
            "vol-core-live-orphan",
            "vm-core-live",
            &core_destination_handoff_owner("core-live"),
        )
        .await;
        seed_raw_unknown_lane_migration(&pool, "unknown-terminal", "Failed", -10_800, -3_600).await;
        let unknown_volume = seed_prepared_ticket(
            &pool,
            "vol-unknown-orphan",
            "vm-unknown-terminal",
            "op-unknown-terminal",
        )
        .await;

        let reaper = test_reaper(pool.clone(), 60);
        let released = reaper.release_orphaned_handoff_tickets_lane_aware().await;
        assert_eq!(released, 1, "only the terminal legacy ticket is swept");
        let lease_repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        let legacy_lease = lease_repo
            .get(&legacy_volume)
            .await
            .expect("read legacy lease")
            .expect("legacy lease exists");
        assert_eq!(legacy_lease.state, chv_controlplane_store::LeaseState::Held);
        assert!(legacy_lease.handoff_destination_node_id.is_none());
        let core_lease = lease_repo
            .get(&core_volume)
            .await
            .expect("read core lease")
            .expect("core lease exists");
        assert_eq!(
            core_lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "Core rows are never released by the legacy orphan sweep"
        );
        assert!(core_lease.handoff_destination_node_id.is_some());
        let core_live_lease = lease_repo
            .get(&core_live_volume)
            .await
            .expect("read live Core lease")
            .expect("live Core lease exists");
        assert_eq!(
            core_live_lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "live Core canonical tickets are never released by the legacy orphan sweep"
        );
        let live_core_owner = core_destination_handoff_owner("core-live");
        assert_eq!(
            core_live_lease.handoff_operation_id.as_deref(),
            Some(live_core_owner.as_str())
        );
        let unknown_lease = lease_repo
            .get(&unknown_volume)
            .await
            .expect("read unknown-lane lease")
            .expect("unknown-lane lease exists");
        assert_eq!(
            unknown_lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "unknown-lane rows are never released by the legacy orphan sweep"
        );
        assert!(unknown_lease.handoff_destination_node_id.is_some());
    }

    #[tokio::test]
    async fn core_cancel_drain_confirms_pre_send_only_from_observation_and_scopes_tickets() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-cancel-presend";
        seed_core_migration(&pool, id, "Prepared", -10_800, -3_600).await;
        let operation_id = format!("op-{id}");
        let vm_id = format!("vm-{id}");
        let handoff_owner = core_destination_handoff_owner(id);
        let volume =
            seed_prepared_ticket(&pool, "vol-core-cancel-presend", &vm_id, &handoff_owner).await;

        // A second, unrelated Core preparation owns its own ticket. The
        // owner-scoped cleanup must never release it.
        let other_id = "core-cancel-other";
        seed_core_migration(&pool, other_id, "Prepared", -10_800, -3_600).await;
        let other_volume = seed_prepared_ticket(
            &pool,
            "vol-core-cancel-other",
            &format!("vm-{other_id}"),
            &core_destination_handoff_owner(other_id),
        )
        .await;

        let outcome = crate::migration::request_migration_cancel(&pool, id)
            .await
            .expect("request Core cancel");
        assert_eq!(outcome, crate::migration::CancelMigrationOutcome::Requested);

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = FakeCoreNodeState::destination(observed_ms);
        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .drain_pending_core_cancels()
            .await
            .expect("Core pre-send cancel drain succeeds");

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "RolledBack");
        assert_eq!(record.core_cancel_state, "confirmed");
        assert_eq!(record.core_cleanup_pending, 0);
        assert_eq!(record.core_cleanup_error, None);
        assert_eq!(
            record.core_cancel_observed_at.as_deref(),
            Some(
                observed_ms_to_rfc3339(observed_ms)
                    .expect("format observation")
                    .as_str()
            )
        );
        assert!(record
            .error_message
            .as_deref()
            .is_some_and(|message| message.starts_with("MIGRATION_CANCELLED:")));

        let (status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_CANCELLED"));

        let lease_repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        let lease = lease_repo
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert!(lease.handoff_destination_node_id.is_none());
        let other_lease = lease_repo
            .get(&other_volume)
            .await
            .expect("read other lease")
            .expect("other lease exists");
        assert_eq!(
            other_lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "owner-scoped cleanup must not release another operation's ticket"
        );

        assert_eq!(core_cancel_requests(&source_state).len(), 1);
        assert_eq!(core_cancel_requests(&dest_state).len(), 1);
        assert_eq!(core_observe_requests(&source_state).len(), 1);
        assert_eq!(core_observe_requests(&dest_state).len(), 1);
        assert!(core_resume_requests(&source_state).is_empty());
        assert!(core_resume_requests(&dest_state).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_cancel_drain_parks_send_or_receiver_race_needs_attention_without_cleanup() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let cases = [
            ("core-cancel-send-race", "send"),
            ("core-cancel-recv-race", "recv"),
        ];
        for (id, _) in cases {
            seed_core_migration(&pool, id, "Prepared", -10_800, -3_600).await;
            seed_prepared_ticket(
                &pool,
                &format!("vol-{id}"),
                &format!("vm-{id}"),
                &core_destination_handoff_owner(id),
            )
            .await;
            let outcome = crate::migration::request_migration_cancel(&pool, id)
                .await
                .expect("request Core cancel");
            assert_eq!(
                outcome,
                crate::migration::CancelMigrationOutcome::Requested,
                "{id}"
            );
        }
        // Simulate the race where the durable send/receiver marker lands
        // between cancel request acceptance and the reaper drain.
        sqlx::query(
            "UPDATE migrations SET send_invoked_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
             WHERE migration_id = 'core-cancel-send-race'",
        )
        .execute(&pool)
        .await
        .expect("mark source send race");
        sqlx::query(
            "UPDATE migrations SET destination_receiver_ready_at = \
                 strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
             WHERE migration_id = 'core-cancel-recv-race'",
        )
        .execute(&pool)
        .await
        .expect("mark receiver-ready race");

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = FakeCoreNodeState::destination(observed_ms);
        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .drain_pending_core_cancels()
            .await
            .expect("Core post-boundary cancel drain succeeds");

        let lease_repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        for (id, marker) in cases {
            let record = MigrationRepository::new(pool.clone())
                .get(id)
                .await
                .expect("read Core migration")
                .expect("Core migration exists");
            assert_eq!(record.phase, "NeedsAttention", "{id}");
            assert_eq!(record.core_cancel_state, "needs_attention", "{id}");
            assert_eq!(record.core_cancel_observed_at, None, "{id}");
            assert_eq!(record.core_cleanup_pending, 0, "{id}");
            assert!(
                record
                    .error_message
                    .as_deref()
                    .is_some_and(|message| message.contains("MIGRATION_CUTOVER_UNKNOWN")),
                "{id}: {:?}",
                record.error_message
            );
            let (status, error_code): (String, Option<String>) =
                sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                    .bind(format!("op-{id}"))
                    .fetch_one(&pool)
                    .await
                    .expect("read operation");
            assert_eq!(status, "Failed", "{id}");
            assert_eq!(
                error_code.as_deref(),
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "{id}"
            );
            let volume_id = format!("vol-{id}");
            let volume = chv_controlplane_types::domain::ResourceId::new(&volume_id).unwrap();
            let lease = lease_repo
                .get(&volume)
                .await
                .expect("read lease")
                .expect("lease exists");
            assert_eq!(
                lease.state,
                chv_controlplane_store::LeaseState::HandoffPrepared,
                "{marker}: post-send/receiver-ready cancellation must not release tickets"
            );
            assert!(lease.handoff_destination_node_id.is_some(), "{marker}");
        }
        assert!(
            core_cancel_requests(&source_state).is_empty(),
            "post-boundary cancellation must not call the agent"
        );
        assert!(
            core_cancel_requests(&dest_state).is_empty(),
            "post-boundary cancellation must not call the agent"
        );
        assert!(core_observe_requests(&source_state).is_empty());
        assert!(core_observe_requests(&dest_state).is_empty());
        assert!(core_resume_requests(&source_state).is_empty());
        assert!(core_resume_requests(&dest_state).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_cancel_cleanup_failure_parks_blocked_and_retry_clears_from_fresh_proof() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let failing_id = "core-cleanup-fail-cancel";
        seed_core_migration(&pool, failing_id, "Prepared", -10_800, -3_600).await;
        let failing_operation = format!("op-{failing_id}");
        let failing_vm = format!("vm-{failing_id}");
        let failing_volume = seed_prepared_ticket(
            &pool,
            "vol-core-cleanup-fail-cancel",
            &failing_vm,
            &core_destination_handoff_owner(failing_id),
        )
        .await;
        let outcome = crate::migration::request_migration_cancel(&pool, failing_id)
            .await
            .expect("request Core cancel");
        assert_eq!(outcome, crate::migration::CancelMigrationOutcome::Requested);

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let failing_dest = Arc::new(FakeCoreNodeState {
            node_id: "dest-node".to_string(),
            observe_status: proto::ObserveVmCoreStateStatus::Found as i32,
            observe_version: 5,
            observe_power: "running".to_string(),
            observed_at_ms: observed_ms,
            cancel_cancelled: true,
            cancel_outcome: "cancelled".to_string(),
            cancel_grpc_code: Mutex::new(None),
            operation_status: Mutex::new(FakeOperationStatus::Unimplemented),
            operation_status_on_cancel: Mutex::new(None),
            status_requests: Mutex::new(Vec::new()),
            cancel_requests: Mutex::new(Vec::new()),
            observe_requests: Mutex::new(Vec::new()),
            resume_requests: Mutex::new(Vec::new()),
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, failing_dest.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern.clone())
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .drain_pending_core_cancels()
            .await
            .expect("failing Core cancel cleanup parks truthfully");

        let record = MigrationRepository::new(pool.clone())
            .get(failing_id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "NeedsAttention");
        assert_eq!(record.core_cancel_state, "blocked");
        assert_eq!(record.core_cancel_observed_at, None);
        assert_eq!(record.core_cleanup_pending, 1);
        assert!(record.core_cleanup_error.as_deref().is_some_and(
            |error| error.contains("destination staging/tombstone observation rejected")
        ));
        assert!(record
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("MIGRATION_CLEANUP_PENDING")));
        let (status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(&failing_operation)
                .fetch_one(&pool)
                .await
                .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_CLEANUP_PENDING"));
        let lease_repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        let failing_lease = lease_repo
            .get(&failing_volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(
            failing_lease.state,
            chv_controlplane_store::LeaseState::Held,
            "owner-scoped pre-send cleanup proof may release the canceled row's ticket"
        );
        assert_eq!(core_cancel_requests(&source_state).len(), 1);
        assert_eq!(core_cancel_requests(&failing_dest).len(), 1);
        assert_eq!(core_observe_requests(&failing_dest).len(), 1);
        source_server.abort();
        dest_server.abort();

        // Seed a second row that was parked cleanup-pending/blocked by an
        // earlier failure. Its retry must prove cleanup on both roles, clear
        // the pending marker, and confirm cancellation only from the fresh
        // observation while leaving the terminal phase intact.
        let retry_id = "core-cleanup-retry-cancel";
        seed_core_migration(&pool, retry_id, "Prepared", -10_800, -3_600).await;
        let retry_operation = format!("op-{retry_id}");
        let retry_vm = format!("vm-{retry_id}");
        let retry_volume = seed_prepared_ticket(
            &pool,
            "vol-core-cleanup-retry-cancel",
            &retry_vm,
            &core_destination_handoff_owner(retry_id),
        )
        .await;
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind("vm-core-cleanup-retry-other")
            .bind("vm-core-cleanup-retry-other")
            .execute(&pool)
            .await
            .expect("insert other vm");
        let other_volume = seed_prepared_ticket(
            &pool,
            "vol-core-cleanup-retry-other",
            "vm-core-cleanup-retry-other",
            "op-core-cleanup-retry-other",
        )
        .await;
        sqlx::query(
            r#"UPDATE migrations
                  SET phase = 'NeedsAttention',
                      core_cleanup_pending = 1,
                      core_cleanup_error = 'prior cleanup failure',
                      core_cancel_state = 'blocked',
                      cancel_requested_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                WHERE migration_id = ?"#,
        )
        .bind(retry_id)
        .execute(&pool)
        .await
        .expect("seed parked cleanup-pending cancel row");

        let retry_observed_ms = chv_common::now_unix_ms();
        let retry_source = FakeCoreNodeState::source(retry_observed_ms);
        let retry_dest = FakeCoreNodeState::destination(retry_observed_ms);
        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, retry_source.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, retry_dest.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .drain_pending_core_cleanup()
            .await
            .expect("Core cleanup retry succeeds");

        let retry_record = MigrationRepository::new(pool.clone())
            .get(retry_id)
            .await
            .expect("read retried Core migration")
            .expect("retried Core migration exists");
        assert_eq!(
            retry_record.phase, "NeedsAttention",
            "cleanup retry must not resurrect a terminal row"
        );
        assert_eq!(retry_record.core_cleanup_pending, 0);
        assert_eq!(retry_record.core_cleanup_error, None);
        assert_eq!(retry_record.core_cancel_state, "confirmed");
        assert_eq!(
            retry_record.core_cancel_observed_at.as_deref(),
            Some(
                observed_ms_to_rfc3339(retry_observed_ms)
                    .expect("format observation")
                    .as_str()
            )
        );
        let (status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(&retry_operation)
                .fetch_one(&pool)
                .await
                .expect("read retried operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_CANCELLED"));
        let retry_lease = lease_repo
            .get(&retry_volume)
            .await
            .expect("read retry lease")
            .expect("retry lease exists");
        assert_eq!(retry_lease.state, chv_controlplane_store::LeaseState::Held);
        let other_lease = lease_repo
            .get(&other_volume)
            .await
            .expect("read other lease")
            .expect("other lease exists");
        assert_eq!(
            other_lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "cleanup retry must stay owner-scoped"
        );
        // Both the earlier failed row (still cleanup-pending) and the newly
        // parked row converge on this retry pass, each exactly once.
        assert_eq!(core_cancel_requests(&retry_source).len(), 2);
        assert_eq!(core_cancel_requests(&retry_dest).len(), 2);
        assert_eq!(core_observe_requests(&retry_source).len(), 2);
        assert_eq!(core_observe_requests(&retry_dest).len(), 2);
        let converged = MigrationRepository::new(pool.clone())
            .get(failing_id)
            .await
            .expect("read originally failed Core migration")
            .expect("originally failed Core migration exists");
        assert_eq!(converged.core_cleanup_pending, 0);
        assert_eq!(converged.core_cleanup_error, None);
        assert_eq!(converged.core_cancel_state, "confirmed");
        assert_eq!(converged.phase, "NeedsAttention");
        assert!(core_resume_requests(&retry_source).is_empty());
        assert!(core_resume_requests(&retry_dest).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_cancel_fence_failure_parks_needs_attention_without_cleanup() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-bad-fence-cancel";
        let operation_id = format!("op-{id}");
        let vm_id = format!("vm-{id}");
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(&vm_id)
            .bind(&vm_id)
            .execute(&pool)
            .await
            .expect("insert vm");
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES (?, ?, 'vm', ?, 'Migrate', 'Running',
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .bind(&operation_id)
        .bind(format!("idem-{id}"))
        .bind(&vm_id)
        .execute(&pool)
        .await
        .expect("insert operation");
        let observed_at_ms = chv_common::now_unix_ms();
        MigrationRepository::new(pool.clone())
            .create_core_migration(&chv_controlplane_store::NewCoreMigration {
                migration_id: id,
                operation_id: &operation_id,
                vm_id: &vm_id,
                source_node_id: "source-node",
                destination_node_id: "dest-node",
                source_expected_vm_version: 11,
                destination_expected_vm_version: 1,
                placement_generation: 7,
                handoff_epoch: 8,
                // Deliberately non-deterministic role ids: the reaper must
                // fail closed before any agent call or ticket release.
                source_core_operation_id: "wrong-source-op",
                destination_core_operation_id: "wrong-dest-op",
                cancel_source_core_operation_id: "wrong-cancel-source-op",
                cancel_destination_core_operation_id: "wrong-cancel-dest-op",
                source_observed_at_ms: observed_at_ms,
                destination_observed_at_ms: observed_at_ms,
                preflight_report_json: None,
            })
            .await
            .expect("create malformed-fence Core migration row");
        sqlx::query(
            r#"UPDATE migrations
                  SET phase = 'Prepared',
                      core_cancel_state = 'requested',
                      cancel_requested_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                WHERE migration_id = ?"#,
        )
        .bind(id)
        .execute(&pool)
        .await
        .expect("mark Core cancel requested");
        for node in ["source-node", "dest-node"] {
            sqlx::query(
                "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)",
            )
            .bind(node)
            .bind(node)
            .bind(node)
            .execute(&pool)
            .await
            .expect("seed node row");
        }
        let volume = seed_prepared_ticket(
            &pool,
            "vol-core-bad-fence-cancel",
            &vm_id,
            &core_destination_handoff_owner("core-bad-fence-cancel"),
        )
        .await;

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = FakeCoreNodeState::destination(observed_ms);
        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .drain_pending_core_cancels()
            .await
            .expect("malformed Core fence parks fail closed");

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "NeedsAttention");
        assert_eq!(record.core_cancel_state, "needs_attention");
        assert_eq!(record.core_cancel_observed_at, None);
        assert_eq!(record.core_cleanup_pending, 0);
        assert!(record
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("MIGRATION_PRECONDITION_FAILED")));
        let (status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_PRECONDITION_FAILED"));
        let lease = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "fence failure must not release tickets"
        );
        assert!(core_cancel_requests(&source_state).is_empty());
        assert!(core_cancel_requests(&dest_state).is_empty());
        assert!(core_observe_requests(&source_state).is_empty());
        assert!(core_observe_requests(&dest_state).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_cancel_missing_migration_generation_parks_without_cleanup() {
        for (index, invalid_generation) in [None, Some(0i64), Some(-1i64)].into_iter().enumerate() {
            let test_db = TestDb::new().await;
            let pool = test_db.pool.clone();
            let id = format!("core-missing-migration-generation-{index}");
            seed_core_migration(&pool, &id, "Prepared", -10_800, -3_600).await;
            let operation_id = format!("op-{id}");
            sqlx::query("UPDATE operations SET desired_generation = ? WHERE operation_id = ?")
                .bind(invalid_generation)
                .bind(&operation_id)
                .execute(&pool)
                .await
                .expect("set invalid desired_generation");
            sqlx::query(
                r#"UPDATE migrations
                      SET core_cancel_state = 'requested',
                          cancel_requested_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                    WHERE migration_id = ?"#,
            )
            .bind(&id)
            .execute(&pool)
            .await
            .expect("mark Core cancel requested");

            let observed_ms = chv_common::now_unix_ms();
            let source_state = FakeCoreNodeState::source(observed_ms);
            let dest_state = FakeCoreNodeState::destination(observed_ms);
            let dir = tempfile::tempdir().expect("tempdir");
            let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
            let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
            let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
            let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
                .with_timeout_secs(60)
                .with_pending_cancel_timeout(Duration::from_secs(2));

            reaper
                .drain_pending_core_cancels()
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "invalid generation {invalid_generation:?} must park fail closed: {error}"
                    )
                });

            let record = MigrationRepository::new(pool.clone())
                .get(&id)
                .await
                .expect("read Core migration")
                .expect("Core migration exists");
            assert_eq!(
                record.phase, "NeedsAttention",
                "generation {invalid_generation:?}"
            );
            assert_eq!(record.core_cancel_state, "needs_attention");
            assert_eq!(record.core_cleanup_pending, 0);
            assert!(record
                .error_message
                .as_deref()
                .is_some_and(|message| message.contains("MIGRATION_PRECONDITION_FAILED")));
            let (status, error_code): (String, Option<String>) =
                sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                    .bind(&operation_id)
                    .fetch_one(&pool)
                    .await
                    .expect("read operation");
            assert_eq!(status, "Failed");
            assert_eq!(error_code.as_deref(), Some("MIGRATION_PRECONDITION_FAILED"));
            assert!(core_cancel_requests(&source_state).is_empty());
            assert!(core_cancel_requests(&dest_state).is_empty());
            assert!(core_observe_requests(&source_state).is_empty());
            assert!(core_observe_requests(&dest_state).is_empty());
            source_server.abort();
            dest_server.abort();
        }
    }

    #[test]
    fn post_boundary_classification_is_role_scoped_and_marker_limited() {
        fn observation(
            role: proto::MigrationRole,
            local_phase: cellhv_core_types::MigrationPhase,
            mutate: impl FnOnce(&mut proto::MigrationObservation),
        ) -> ValidatedMigrationObservation {
            let mut observation = proto::MigrationObservation {
                role: role as i32,
                local_phase: local_phase.as_str().to_string(),
                ..Default::default()
            };
            mutate(&mut observation);
            ValidatedMigrationObservation {
                operation_state: proto::CoreOperationState::Running,
                operation_error_code: String::new(),
                operation_error_message: String::new(),
                observation,
                local_phase,
            }
        }

        // Destination-only markers on a source role are not source proof.
        let source_with_destination_markers = observation(
            proto::MigrationRole::Source,
            cellhv_core_types::MigrationPhase::Prepared,
            |observation| {
                observation.receiver_ready_at = "2026-01-01T00:00:01Z".to_string();
                observation.receive_started_at = "2026-01-01T00:00:02Z".to_string();
                observation.receive_completed_at = "2026-01-01T00:00:03Z".to_string();
                observation.activation_observed_at = "2026-01-01T00:00:04Z".to_string();
                observation.activated_at = "2026-01-01T00:00:05Z".to_string();
            },
        );
        assert_eq!(
            validated_observation_proves_post_boundary(
                proto::MigrationRole::Source,
                &source_with_destination_markers
            ),
            None
        );

        let source_sent = observation(
            proto::MigrationRole::Source,
            cellhv_core_types::MigrationPhase::Prepared,
            |observation| {
                observation.send_invoked_at = "2026-01-01T00:00:01Z".to_string();
            },
        );
        let proof =
            validated_observation_proves_post_boundary(proto::MigrationRole::Source, &source_sent)
                .expect("source send marker is post-boundary proof");
        assert_eq!(
            proof.send_invoked_at.as_deref(),
            Some("2026-01-01T00:00:01Z")
        );
        assert_eq!(proof.destination_receiver_ready_at, None);

        let source_cutover = observation(
            proto::MigrationRole::Source,
            cellhv_core_types::MigrationPhase::Prepared,
            |observation| {
                observation.cutover_observed_at = "2026-01-01T00:00:02Z".to_string();
            },
        );
        assert!(validated_observation_proves_post_boundary(
            proto::MigrationRole::Source,
            &source_cutover
        )
        .is_some());

        let source_phase = observation(
            proto::MigrationRole::Source,
            cellhv_core_types::MigrationPhase::Transferring,
            |_| {},
        );
        assert!(validated_observation_proves_post_boundary(
            proto::MigrationRole::Source,
            &source_phase
        )
        .is_some());

        // Source-only markers on a destination role are not destination proof.
        let dest_with_source_marker = observation(
            proto::MigrationRole::Destination,
            cellhv_core_types::MigrationPhase::Accepted,
            |observation| {
                observation.send_invoked_at = "2026-01-01T00:00:01Z".to_string();
            },
        );
        assert_eq!(
            validated_observation_proves_post_boundary(
                proto::MigrationRole::Destination,
                &dest_with_source_marker
            ),
            None
        );

        let dest_ready = observation(
            proto::MigrationRole::Destination,
            cellhv_core_types::MigrationPhase::Accepted,
            |observation| {
                observation.receiver_ready_at = "2026-01-01T00:00:03Z".to_string();
            },
        );
        let proof = validated_observation_proves_post_boundary(
            proto::MigrationRole::Destination,
            &dest_ready,
        )
        .expect("destination receiver-ready marker is post-boundary proof");
        assert_eq!(
            proof.destination_receiver_ready_at.as_deref(),
            Some("2026-01-01T00:00:03Z")
        );
        assert_eq!(proof.send_invoked_at, None);

        let unspecified = observation(
            proto::MigrationRole::Unspecified,
            cellhv_core_types::MigrationPhase::Transferring,
            |_| {},
        );
        assert_eq!(
            validated_observation_proves_post_boundary(
                proto::MigrationRole::Unspecified,
                &unspecified
            ),
            None
        );
    }

    #[tokio::test]
    async fn core_terminal_cleanup_pending_observed_receiver_ready_parks_without_cleanup() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-observed-terminal-cleanup";
        seed_core_migration(&pool, id, "NeedsAttention", -10_800, -3_600).await;
        let vm_id = format!("vm-{id}");
        let operation_id = format!("op-{id}");
        let volume = seed_prepared_ticket(
            &pool,
            "vol-obs-terminal",
            &vm_id,
            &core_destination_handoff_owner(id),
        )
        .await;
        let existing_completed_at = "2026-01-01T00:00:00Z";
        sqlx::query(
            r#"UPDATE migrations
                  SET core_cleanup_pending = 1,
                      core_cleanup_error = 'prior cleanup failure',
                      core_cancel_state = 'blocked',
                      agent_cancel_pending = 1,
                      reaper_resume_state = 'pending',
                      completed_at = ?
                WHERE migration_id = ?"#,
        )
        .bind(existing_completed_at)
        .bind(id)
        .execute(&pool)
        .await
        .expect("seed terminal cleanup-pending row");

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = FakeCoreNodeState::destination(observed_ms);
        set_fake_operation_status(
            &source_state,
            FakeOperationStatus::response(fake_core_migration_response(
                id,
                proto::MigrationRole::Source,
                "prepared",
                "",
                "",
            )),
        );
        let receiver_ready_at = "2026-01-01T00:00:05Z";
        set_fake_operation_status(
            &dest_state,
            FakeOperationStatus::response(fake_core_migration_response(
                id,
                proto::MigrationRole::Destination,
                "prepared",
                "",
                receiver_ready_at,
            )),
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .drain_pending_core_cleanup()
            .await
            .expect("observed post-boundary park succeeds");

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "NeedsAttention");
        assert!(record
            .error_message
            .as_deref()
            .is_some_and(|message| message.starts_with("MIGRATION_CUTOVER_UNKNOWN")));
        assert_eq!(record.core_cancel_state, "needs_attention");
        assert_eq!(record.core_cleanup_pending, 0);
        assert_eq!(record.core_cleanup_error, None);
        assert_eq!(record.agent_cancel_pending, 0);
        assert_eq!(record.reaper_resume_state.as_deref(), Some("blocked"));
        assert_eq!(record.send_invoked_at, None);
        assert_eq!(
            record.destination_receiver_ready_at.as_deref(),
            Some(receiver_ready_at)
        );
        assert_eq!(
            record.completed_at.as_deref(),
            Some(existing_completed_at),
            "existing completed_at must be preserved"
        );

        let (status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_CUTOVER_UNKNOWN"));

        let lease = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "observed post-boundary proof must not release prepared tickets"
        );
        assert!(core_cancel_requests(&source_state).is_empty());
        assert!(core_cancel_requests(&dest_state).is_empty());
        assert!(core_observe_requests(&source_state).is_empty());
        assert!(core_observe_requests(&dest_state).is_empty());
        assert!(core_resume_requests(&source_state).is_empty());
        assert!(core_resume_requests(&dest_state).is_empty());
        let source_requests = core_status_requests(&source_state);
        let dest_requests = core_status_requests(&dest_state);
        assert!(!source_requests.is_empty());
        assert!(!dest_requests.is_empty());
        assert_eq!(source_requests[0].generation, 9000);
        assert_eq!(source_requests[0].role, proto::MigrationRole::Source as i32);
        assert_eq!(
            dest_requests[0].role,
            proto::MigrationRole::Destination as i32
        );
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_cancel_drain_parks_on_validated_source_or_destination_observation_without_cleanup(
    ) {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        for (case, source_proof) in [("source", true), ("destination", false)] {
            let id = format!("core-observed-cancel-{case}");
            seed_core_migration(&pool, &id, "Prepared", -10_800, -3_600).await;
            let vm_id = format!("vm-{id}");
            let volume = seed_prepared_ticket(
                &pool,
                &format!("vol-obs-{case}"),
                &vm_id,
                &core_destination_handoff_owner(&id),
            )
            .await;
            let outcome = crate::migration::request_migration_cancel(&pool, &id)
                .await
                .expect("request Core cancel");
            assert_eq!(outcome, crate::migration::CancelMigrationOutcome::Requested);

            let observed_ms = chv_common::now_unix_ms();
            let source_state = FakeCoreNodeState::source(observed_ms);
            let dest_state = FakeCoreNodeState::destination(observed_ms);
            let source_send_at = "2026-01-01T00:00:04Z";
            let destination_ready_at = "2026-01-01T00:00:06Z";
            set_fake_operation_status(
                &source_state,
                FakeOperationStatus::response(fake_core_migration_response(
                    &id,
                    proto::MigrationRole::Source,
                    "prepared",
                    if source_proof { source_send_at } else { "" },
                    "",
                )),
            );
            set_fake_operation_status(
                &dest_state,
                FakeOperationStatus::response(fake_core_migration_response(
                    &id,
                    proto::MigrationRole::Destination,
                    "prepared",
                    "",
                    if source_proof {
                        ""
                    } else {
                        destination_ready_at
                    },
                )),
            );

            let dir = tempfile::tempdir().expect("tempdir");
            let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
            let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
            let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
            let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
                .with_timeout_secs(60)
                .with_pending_cancel_timeout(Duration::from_secs(2));

            reaper
                .drain_pending_core_cancels()
                .await
                .expect("Core cancel drain parks observed post-boundary row");

            let record = MigrationRepository::new(pool.clone())
                .get(&id)
                .await
                .expect("read Core migration")
                .expect("Core migration exists");
            assert_eq!(record.phase, "NeedsAttention", "{case}");
            assert_eq!(record.core_cancel_state, "needs_attention", "{case}");
            assert_eq!(record.core_cancel_observed_at, None, "{case}");
            assert_eq!(record.core_cleanup_pending, 0, "{case}");
            assert_eq!(record.core_cleanup_error, None, "{case}");
            assert!(
                record
                    .error_message
                    .as_deref()
                    .is_some_and(|message| message.starts_with("MIGRATION_CUTOVER_UNKNOWN")),
                "{case}"
            );
            if source_proof {
                assert_eq!(record.send_invoked_at.as_deref(), Some(source_send_at));
                assert_eq!(record.destination_receiver_ready_at, None);
            } else {
                assert_eq!(record.send_invoked_at, None);
                assert_eq!(
                    record.destination_receiver_ready_at.as_deref(),
                    Some(destination_ready_at)
                );
            }
            let (status, error_code): (String, Option<String>) =
                sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                    .bind(format!("op-{id}"))
                    .fetch_one(&pool)
                    .await
                    .expect("read operation");
            assert_eq!(status, "Failed", "{case}");
            assert_eq!(
                error_code.as_deref(),
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "{case}"
            );
            let lease = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone())
                .get(&volume)
                .await
                .expect("read lease")
                .expect("lease exists");
            assert_eq!(
                lease.state,
                chv_controlplane_store::LeaseState::HandoffPrepared,
                "{case}: observed post-boundary proof must not release prepared tickets"
            );
            assert!(core_cancel_requests(&source_state).is_empty(), "{case}");
            assert!(core_cancel_requests(&dest_state).is_empty(), "{case}");
            assert!(core_observe_requests(&source_state).is_empty(), "{case}");
            assert!(core_observe_requests(&dest_state).is_empty(), "{case}");
            assert!(core_resume_requests(&source_state).is_empty(), "{case}");
            assert!(core_resume_requests(&dest_state).is_empty(), "{case}");
            source_server.abort();
            dest_server.abort();
        }
    }

    #[tokio::test]
    async fn core_invalid_observation_is_not_boundary_proof_and_cleanup_stays_fail_closed() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-observed-invalid";
        seed_core_migration(&pool, id, "Prepared", -10_800, -3_600).await;
        let operation_id = format!("op-{id}");
        let vm_id = format!("vm-{id}");
        let _volume = seed_prepared_ticket(
            &pool,
            "vol-obs-invalid",
            &vm_id,
            &core_destination_handoff_owner(id),
        )
        .await;

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = Arc::new(FakeCoreNodeState {
            node_id: "dest-node".to_string(),
            observe_status: proto::ObserveVmCoreStateStatus::Found as i32,
            observe_version: 5,
            observe_power: "running".to_string(),
            observed_at_ms: observed_ms,
            cancel_cancelled: true,
            cancel_outcome: "cancelled".to_string(),
            cancel_grpc_code: Mutex::new(None),
            operation_status: Mutex::new(FakeOperationStatus::Unimplemented),
            operation_status_on_cancel: Mutex::new(None),
            cancel_requests: Mutex::new(Vec::new()),
            status_requests: Mutex::new(Vec::new()),
            observe_requests: Mutex::new(Vec::new()),
            resume_requests: Mutex::new(Vec::new()),
        });
        // Source: otherwise-proof send marker with a generation identity
        // mismatch (7 instead of the persisted operation generation 9000).
        let mut source_response = fake_core_migration_response(
            id,
            proto::MigrationRole::Source,
            "prepared",
            "2026-01-01T00:00:04Z",
            "",
        );
        source_response
            .operation
            .as_mut()
            .expect("operation")
            .generation = 7;
        set_fake_operation_status(
            &source_state,
            FakeOperationStatus::response(source_response),
        );
        // Destination: receiver-ready marker that is not a valid RFC3339
        // timestamp, so validation must reject it rather than treating it as
        // receiver-ready proof.
        let mut dest_response = fake_core_migration_response(
            id,
            proto::MigrationRole::Destination,
            "prepared",
            "",
            "not-a-timestamp",
        );
        dest_response
            .migration
            .as_mut()
            .expect("migration")
            .receiver_ready_at = "not-a-timestamp".to_string();
        set_fake_operation_status(&dest_state, FakeOperationStatus::response(dest_response));

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .reap_stuck_migrations()
            .await
            .expect("invalid observations keep fail-closed cleanup path");

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "NeedsAttention");
        assert_eq!(record.core_cancel_observed_at, None);
        assert_eq!(record.core_cleanup_pending, 1);
        assert_eq!(record.core_cancel_state, "needs_attention");
        assert_eq!(record.send_invoked_at, None);
        assert_eq!(record.destination_receiver_ready_at, None);
        assert!(record.core_cleanup_error.as_deref().is_some_and(
            |error| error.contains("destination staging/tombstone observation rejected")
        ));
        assert!(record
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("pre-send cleanup failed")));
        let (status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_STALLED"));
        assert_eq!(core_cancel_requests(&source_state).len(), 1);
        assert_eq!(core_cancel_requests(&dest_state).len(), 1);
        assert_eq!(core_observe_requests(&dest_state).len(), 1);
        assert!(core_observe_requests(&source_state).is_empty());
        assert!(core_resume_requests(&source_state).is_empty());
        assert!(core_resume_requests(&dest_state).is_empty());
        assert!(!core_status_requests(&source_state).is_empty());
        assert!(!core_status_requests(&dest_state).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_cleanup_cancel_race_reobserves_receiver_ready_and_parks_without_cleanup() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-observed-race-drain";
        seed_core_migration(&pool, id, "NeedsAttention", -10_800, -3_600).await;
        let operation_id = format!("op-{id}");
        let vm_id = format!("vm-{id}");
        let volume = seed_prepared_ticket(
            &pool,
            "vol-obs-race-drain",
            &vm_id,
            &core_destination_handoff_owner(id),
        )
        .await;
        let existing_completed_at = "2026-01-01T00:00:00Z";
        sqlx::query(
            r#"UPDATE migrations
                  SET core_cleanup_pending = 1,
                      core_cleanup_error = 'prior cleanup failure',
                      core_cancel_state = 'blocked',
                      cancel_requested_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      agent_cancel_pending = 1,
                      reaper_resume_state = 'pending',
                      completed_at = ?
                WHERE migration_id = ?"#,
        )
        .bind(existing_completed_at)
        .bind(id)
        .execute(&pool)
        .await
        .expect("seed terminal cleanup-pending row");

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = FakeCoreNodeState::destination(observed_ms);
        set_fake_operation_status(
            &source_state,
            FakeOperationStatus::response(fake_core_migration_response(
                id,
                proto::MigrationRole::Source,
                "prepared",
                "",
                "",
            )),
        );
        set_fake_operation_status(
            &dest_state,
            FakeOperationStatus::response(fake_core_migration_response(
                id,
                proto::MigrationRole::Destination,
                "prepared",
                "",
                "",
            )),
        );
        let receiver_ready_at = "2026-01-01T00:00:07Z";
        set_fake_cancel_grpc_code(&dest_state, Some(tonic::Code::Unavailable));
        set_fake_operation_status_on_cancel(
            &dest_state,
            FakeOperationStatus::response(fake_core_migration_response(
                id,
                proto::MigrationRole::Destination,
                "prepared",
                "",
                receiver_ready_at,
            )),
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .drain_pending_core_cleanup()
            .await
            .expect("post-failure observation parks the raced row");

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "NeedsAttention");
        assert!(record
            .error_message
            .as_deref()
            .is_some_and(|message| message.starts_with("MIGRATION_CUTOVER_UNKNOWN")));
        assert_eq!(record.core_cancel_state, "needs_attention");
        assert_eq!(record.core_cleanup_pending, 0);
        assert_eq!(record.core_cleanup_error, None);
        assert_eq!(record.agent_cancel_pending, 0);
        assert_eq!(record.reaper_resume_state.as_deref(), Some("blocked"));
        assert_eq!(record.send_invoked_at, None);
        assert_eq!(
            record.destination_receiver_ready_at.as_deref(),
            Some(receiver_ready_at)
        );
        assert_eq!(record.completed_at.as_deref(), Some(existing_completed_at));
        let (status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_CUTOVER_UNKNOWN"));
        let lease = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "cancel failure before cleanup proof must not release tickets"
        );
        assert_eq!(core_cancel_requests(&source_state).len(), 1);
        assert_eq!(core_cancel_requests(&dest_state).len(), 1);
        assert!(core_observe_requests(&source_state).is_empty());
        assert!(core_observe_requests(&dest_state).is_empty());
        assert!(core_resume_requests(&source_state).is_empty());
        assert!(core_resume_requests(&dest_state).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    #[tokio::test]
    async fn core_reap_cancel_race_reobserves_receiver_ready_and_clears_cleanup_claim() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let id = "core-observed-race-reap";
        seed_core_migration(&pool, id, "Prepared", -10_800, -3_600).await;
        let operation_id = format!("op-{id}");
        let vm_id = format!("vm-{id}");
        let volume = seed_prepared_ticket(
            &pool,
            "vol-obs-race-reap",
            &vm_id,
            &core_destination_handoff_owner(id),
        )
        .await;

        let observed_ms = chv_common::now_unix_ms();
        let source_state = FakeCoreNodeState::source(observed_ms);
        let dest_state = FakeCoreNodeState::destination(observed_ms);
        set_fake_operation_status(
            &source_state,
            FakeOperationStatus::response(fake_core_migration_response(
                id,
                proto::MigrationRole::Source,
                "prepared",
                "",
                "",
            )),
        );
        set_fake_operation_status(
            &dest_state,
            FakeOperationStatus::response(fake_core_migration_response(
                id,
                proto::MigrationRole::Destination,
                "prepared",
                "",
                "",
            )),
        );
        let receiver_ready_at = "2026-01-01T00:00:08Z";
        set_fake_cancel_grpc_code(&dest_state, Some(tonic::Code::Unavailable));
        set_fake_operation_status_on_cancel(
            &dest_state,
            FakeOperationStatus::response(fake_core_migration_response(
                id,
                proto::MigrationRole::Destination,
                "prepared",
                "",
                receiver_ready_at,
            )),
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let (pattern, source_socket, dest_socket) = per_node_pattern(dir.path());
        let source_server = spawn_core_node_agent(&source_socket, source_state.clone());
        let dest_server = spawn_core_node_agent(&dest_socket, dest_state.clone());
        let reaper = MigrationReaper::new(pool.clone(), NodeClientPool::new(), pattern)
            .with_timeout_secs(60)
            .with_pending_cancel_timeout(Duration::from_secs(2));

        reaper
            .reap_stuck_migrations()
            .await
            .expect("post-failure observation parks the raced row");

        let record = MigrationRepository::new(pool.clone())
            .get(id)
            .await
            .expect("read Core migration")
            .expect("Core migration exists");
        assert_eq!(record.phase, "NeedsAttention");
        assert!(record
            .error_message
            .as_deref()
            .is_some_and(|message| message.starts_with("MIGRATION_CUTOVER_UNKNOWN")));
        assert_eq!(record.core_cancel_state, "needs_attention");
        assert_eq!(record.core_cleanup_pending, 0);
        assert_eq!(record.core_cleanup_error, None);
        assert_eq!(record.agent_cancel_pending, 0);
        assert_eq!(record.reaper_resume_state.as_deref(), Some("blocked"));
        assert_eq!(record.send_invoked_at, None);
        assert_eq!(
            record.destination_receiver_ready_at.as_deref(),
            Some(receiver_ready_at)
        );
        let (status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_CUTOVER_UNKNOWN"));
        let lease = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "cancel failure before cleanup proof must not release tickets"
        );
        assert_eq!(core_cancel_requests(&source_state).len(), 1);
        assert_eq!(core_cancel_requests(&dest_state).len(), 1);
        assert!(core_observe_requests(&source_state).is_empty());
        assert!(core_observe_requests(&dest_state).is_empty());
        assert!(core_resume_requests(&source_state).is_empty());
        assert!(core_resume_requests(&dest_state).is_empty());
        source_server.abort();
        dest_server.abort();
    }

    // ---------------------------------------------------------------------
    // P7-6 Lane R1: migration reaper node re-home observation hook
    // ---------------------------------------------------------------------

    fn test_rehome_service(pool: &StorePool) -> crate::NodeRehomeService {
        crate::NodeRehomeService::new(crate::LifecycleServiceImplementation::new(
            chv_controlplane_store::NodeRepository::new(pool.clone()),
            chv_controlplane_store::OperationRepository::new(pool.clone()),
            chv_controlplane_store::EventRepository::new(pool.clone()),
            chv_controlplane_store::DesiredStateRepository::new(pool.clone()),
        ))
    }

    async fn seed_bound_rehome_entry(
        pool: &StorePool,
        plan_id: &str,
        migration_id: &str,
    ) -> String {
        seed_core_migration(pool, migration_id, "Prepared", -10_800, -3_600).await;
        let vm_id = format!("vm-{migration_id}");
        let operation_id = format!("op-{migration_id}");
        sqlx::query("UPDATE vms SET node_id = 'source-node' WHERE vm_id = ?")
            .bind(&vm_id)
            .execute(pool)
            .await
            .expect("place VM on source node");
        let repo = chv_controlplane_store::NodeRehomeRepository::new(pool.clone());
        repo.create_or_reuse_plan(
            &chv_controlplane_store::CreateNodeRehomePlanInput {
                plan_id: plan_id.to_string(),
                node_id: "source-node".to_string(),
                target_node_id: Some("dest-node".to_string()),
                allow_workload_stop: false,
                requested_by: Some("operator".to_string()),
                reason: Some("explicit drain".to_string()),
                operation_id: Some(format!("op-{plan_id}")),
            },
            None,
        )
        .await
        .expect("create re-home plan");
        let added = repo
            .add_entry(
                &chv_controlplane_store::AddNodeRehomePlanEntryInput {
                    plan_id: plan_id.to_string(),
                    vm_id: vm_id.clone(),
                    requested_by: Some("operator".to_string()),
                },
                None,
            )
            .await
            .expect("add re-home entry");
        let started = repo
            .start_entry_preflight(
                &chv_controlplane_store::StartNodeRehomeEntryPreflightInput {
                    plan_id: plan_id.to_string(),
                    vm_id: vm_id.clone(),
                    expected_generation: added.entry.generation,
                    actor: Some("test".to_string()),
                },
                None,
            )
            .await
            .expect("start entry preflight");
        let bound = repo
            .bind_entry_migration(
                &chv_controlplane_store::BindNodeRehomeMigrationInput {
                    plan_id: plan_id.to_string(),
                    vm_id: vm_id.clone(),
                    expected_generation: started.generation,
                    destination_node_id: "dest-node".to_string(),
                    migration_id: migration_id.to_string(),
                    operation_id,
                    placement_generation: 7,
                    source_expected_vm_version: 11,
                    destination_expected_vm_version: 1,
                    handoff_epoch: 8,
                    preflight_report_json: Some("{\"ok\":true}".to_string()),
                    actor: Some("test".to_string()),
                },
                None,
            )
            .await
            .expect("bind Core migration to re-home entry");
        assert_eq!(bound.state, "Migrating", "{bound:?}");
        vm_id
    }

    async fn mark_core_migration_completed(pool: &StorePool, migration_id: &str) {
        let repo = MigrationRepository::new(pool.clone());
        assert!(repo
            .mark_core_destination_receiver_ready(migration_id)
            .await
            .expect("mark receiver ready"));
        assert_eq!(
            repo.mark_core_send_invoked(migration_id)
                .await
                .expect("mark send invoked"),
            chv_controlplane_store::SendInvocation::Marked
        );
        assert!(repo
            .mark_core_destination_activation_observed(migration_id)
            .await
            .expect("mark activation observed"));
        assert!(repo
            .mark_core_destination_promoted(migration_id)
            .await
            .expect("mark destination promoted"));
        sqlx::query(
            "UPDATE migrations \
                SET phase = 'Completed', error_message = NULL, \
                    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
              WHERE migration_id = ?",
        )
        .bind(migration_id)
        .execute(pool)
        .await
        .expect("mark migration completed");
    }

    async fn rehome_entry_state(
        pool: &StorePool,
        plan_id: &str,
        vm_id: &str,
    ) -> chv_controlplane_store::NodeRehomePlanEntryRow {
        chv_controlplane_store::NodeRehomeRepository::new(pool.clone())
            .get_entry(plan_id, vm_id)
            .await
            .expect("read re-home entry")
            .expect("re-home entry exists")
    }

    async fn rehome_plan_state(
        pool: &StorePool,
        plan_id: &str,
    ) -> chv_controlplane_store::NodeRehomePlanRow {
        chv_controlplane_store::NodeRehomeRepository::new(pool.clone())
            .get_plan(plan_id)
            .await
            .expect("read re-home plan")
            .expect("re-home plan exists")
    }

    #[tokio::test]
    async fn node_rehome_service_defaults_to_none_and_builder_sets_service() {
        let test_db = TestDb::new().await;
        let reaper = test_reaper(test_db.pool.clone(), 60);
        assert!(reaper.node_rehome_service.is_none());

        let reaper = reaper.with_node_rehome_service(test_rehome_service(&test_db.pool));
        assert!(reaper.node_rehome_service.is_some());
    }

    #[tokio::test]
    async fn unset_node_rehome_service_leaves_rehome_state_and_reaps_normally() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let plan_id = "plan-unset";
        let migration_id = "rehome-unset";
        let vm_id = seed_bound_rehome_entry(&pool, plan_id, migration_id).await;
        mark_core_migration_completed(&pool, migration_id).await;
        seed_migration(&pool, "legacy-unset", "ConvergingDisk", -10_800, -3_600).await;

        let reaper =
            test_reaper(pool.clone(), 60).with_pending_cancel_timeout(Duration::from_millis(1));
        reaper.tick_once_for_test().await;

        let entry = rehome_entry_state(&pool, plan_id, &vm_id).await;
        assert_eq!(
            entry.state, "Migrating",
            "an unset re-home hook must not converge entries"
        );
        assert_eq!(rehome_plan_state(&pool, plan_id).await.state, "Active");
        assert_eq!(
            migration_phase(&pool, "legacy-unset").await,
            "Failed",
            "legacy reaping behavior must be unchanged when the hook is unset"
        );
    }

    #[tokio::test]
    async fn wired_node_rehome_service_converges_completed_migration_on_tick() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let plan_id = "plan-converge";
        let migration_id = "rehome-converge";
        let vm_id = seed_bound_rehome_entry(&pool, plan_id, migration_id).await;
        mark_core_migration_completed(&pool, migration_id).await;

        let reaper = test_reaper(pool.clone(), 60)
            .with_pending_cancel_timeout(Duration::from_millis(1))
            .with_node_rehome_service(test_rehome_service(&pool));
        reaper.tick_once_for_test().await;

        let entry = rehome_entry_state(&pool, plan_id, &vm_id).await;
        assert_eq!(entry.state, "Completed", "{entry:?}");
        assert_eq!(
            entry.migration_id.as_deref(),
            Some(migration_id),
            "entry must stay bound to the linked migration"
        );
        let plan = rehome_plan_state(&pool, plan_id).await;
        assert_eq!(
            plan.state, "Active",
            "the plan cannot complete without a fresh node-empty proof"
        );
        assert_eq!(plan.node_empty_proof_observed_at_ms, None);
    }

    #[tokio::test]
    async fn node_rehome_hook_observes_a_migration_reaped_in_the_same_tick() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let plan_id = "plan-order";
        let migration_id = "rehome-order";
        let vm_id = seed_bound_rehome_entry(&pool, plan_id, migration_id).await;
        sqlx::query(
            "UPDATE migrations \
                SET send_invoked_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
              WHERE migration_id = ?",
        )
        .bind(migration_id)
        .execute(&pool)
        .await
        .expect("mark post-send boundary while row stays stale");

        let reaper = test_reaper(pool.clone(), 60)
            .with_pending_cancel_timeout(Duration::from_millis(1))
            .with_node_rehome_service(test_rehome_service(&pool));
        reaper.tick_once_for_test().await;

        assert_eq!(
            migration_phase(&pool, migration_id).await,
            "NeedsAttention",
            "the reaper must reap the stale post-send Core migration first"
        );
        let entry = rehome_entry_state(&pool, plan_id, &vm_id).await;
        assert_eq!(
            entry.state, "NeedsAttention",
            "observation after reap must converge the entry in the same tick"
        );
        let plan = rehome_plan_state(&pool, plan_id).await;
        assert_eq!(plan.state, "NeedsAttention");
    }

    #[tokio::test]
    async fn node_rehome_needs_attention_is_sticky_across_repeated_ticks() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let plan_id = "plan-sticky";
        let migration_id = "rehome-sticky";
        let vm_id = seed_bound_rehome_entry(&pool, plan_id, migration_id).await;
        sqlx::query(
            "UPDATE migrations \
                SET phase = 'NeedsAttention', \
                    error_message = 'post-send report ambiguous', \
                    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
              WHERE migration_id = ?",
        )
        .bind(migration_id)
        .execute(&pool)
        .await
        .expect("park linked migration NeedsAttention");

        let reaper = test_reaper(pool.clone(), 60)
            .with_pending_cancel_timeout(Duration::from_millis(1))
            .with_node_rehome_service(test_rehome_service(&pool));
        reaper.tick_once_for_test().await;

        let entry = rehome_entry_state(&pool, plan_id, &vm_id).await;
        let plan = rehome_plan_state(&pool, plan_id).await;
        assert_eq!(entry.state, "NeedsAttention");
        assert_eq!(plan.state, "NeedsAttention");
        let entry_generation = entry.generation;
        let plan_generation = plan.generation;

        for _ in 0..2 {
            reaper.tick_once_for_test().await;
            let entry = rehome_entry_state(&pool, plan_id, &vm_id).await;
            let plan = rehome_plan_state(&pool, plan_id).await;
            assert_eq!(entry.state, "NeedsAttention");
            assert_eq!(plan.state, "NeedsAttention");
            assert_eq!(
                entry.generation, entry_generation,
                "sticky NeedsAttention must not be rewritten by later ticks"
            );
            assert_eq!(
                plan.generation, plan_generation,
                "sticky NeedsAttention plan must not be rewritten by later ticks"
            );
        }
    }

    #[tokio::test]
    async fn node_rehome_tick_creates_nothing_and_leaves_node_desired_state_unchanged() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        for node in ["source-node", "dest-node"] {
            sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
                .bind(node)
                .bind(node)
                .bind(node)
                .execute(&pool)
                .await
                .expect("seed node");
        }
        for vm_id in ["vm-pending", "vm-unplanned"] {
            sqlx::query(
                "INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, 'source-node', ?)",
            )
            .bind(vm_id)
            .bind(vm_id)
            .execute(&pool)
            .await
            .expect("seed VM");
        }
        sqlx::query(
            "INSERT INTO node_desired_state \
             (node_id, desired_generation, desired_state, scheduling_paused) \
             VALUES ('source-node', 3, 'Draining', 0)",
        )
        .execute(&pool)
        .await
        .expect("seed node desired state");
        let repo = chv_controlplane_store::NodeRehomeRepository::new(pool.clone());
        repo.create_or_reuse_plan(
            &chv_controlplane_store::CreateNodeRehomePlanInput {
                plan_id: "plan-pending".to_string(),
                node_id: "source-node".to_string(),
                target_node_id: Some("dest-node".to_string()),
                allow_workload_stop: false,
                requested_by: Some("operator".to_string()),
                reason: Some("explicit drain".to_string()),
                operation_id: Some("op-plan-pending".to_string()),
            },
            None,
        )
        .await
        .expect("create plan");
        repo.add_entry(
            &chv_controlplane_store::AddNodeRehomePlanEntryInput {
                plan_id: "plan-pending".to_string(),
                vm_id: "vm-pending".to_string(),
                requested_by: Some("operator".to_string()),
            },
            None,
        )
        .await
        .expect("add pending entry");

        let before_plan = rehome_plan_state(&pool, "plan-pending").await;
        let before_entry = rehome_entry_state(&pool, "plan-pending", "vm-pending").await;
        let desired_before: (i64, String, i64) = sqlx::query_as(
            "SELECT desired_generation, desired_state, scheduling_paused \
               FROM node_desired_state WHERE node_id = 'source-node'",
        )
        .fetch_one(&pool)
        .await
        .expect("read desired state");

        let reaper = test_reaper(pool.clone(), 60)
            .with_pending_cancel_timeout(Duration::from_millis(1))
            .with_node_rehome_service(test_rehome_service(&pool));
        reaper.tick_once_for_test().await;
        reaper.tick_once_for_test().await;

        let plan_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM node_rehome_plans")
            .fetch_one(&pool)
            .await
            .expect("count plans");
        let entry_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM node_rehome_plan_entries")
            .fetch_one(&pool)
            .await
            .expect("count entries");
        assert_eq!(plan_count, 1, "reaper ticks must not create plans");
        assert_eq!(entry_count, 1, "reaper ticks must not create entries");
        let plan = rehome_plan_state(&pool, "plan-pending").await;
        let entry = rehome_entry_state(&pool, "plan-pending", "vm-pending").await;
        assert_eq!(plan.state, "Active");
        assert_eq!(plan.generation, before_plan.generation);
        assert_eq!(entry.state, "Pending");
        assert_eq!(entry.generation, before_entry.generation);
        let desired_after: (i64, String, i64) = sqlx::query_as(
            "SELECT desired_generation, desired_state, scheduling_paused \
               FROM node_desired_state WHERE node_id = 'source-node'",
        )
        .fetch_one(&pool)
        .await
        .expect("read desired state");
        assert_eq!(
            desired_after, desired_before,
            "reaper ticks must never mutate node desired state"
        );
    }

    #[tokio::test]
    async fn node_rehome_observe_failure_does_not_abort_reap_or_orphan_sweep() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_migration(&pool, "failure-legacy", "ConvergingDisk", -10_800, -3_600).await;
        let volume = seed_prepared_ticket(
            &pool,
            "vol-failure-legacy",
            "vm-failure-legacy",
            "op-failure-legacy",
        )
        .await;
        sqlx::query("DROP TABLE node_rehome_plan_entries")
            .execute(&pool)
            .await
            .expect("drop re-home entries table");
        sqlx::query("DROP TABLE node_rehome_plans")
            .execute(&pool)
            .await
            .expect("drop re-home plans table");

        let reaper = test_reaper(pool.clone(), 60)
            .with_pending_cancel_timeout(Duration::from_millis(1))
            .with_node_rehome_service(test_rehome_service(&pool));
        reaper.tick_once_for_test().await;

        assert_eq!(
            migration_phase(&pool, "failure-legacy").await,
            "Failed",
            "reap must still run before a failing re-home observation"
        );
        let lease = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone())
            .get(&volume)
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::Held,
            "orphan sweep must still run after a failing re-home observation"
        );
        assert!(lease.handoff_destination_node_id.is_none());
    }

    #[test]
    fn migration_reaper_tick_order_is_reap_rehome_then_orphan_sweep() {
        let source = include_str!("migration_reaper.rs");
        let run_start = source.find("pub async fn run(").expect("run function");
        let run_tail = &source[run_start..];
        let tick_start = run_tail
            .find("async fn tick_once(&self)")
            .expect("tick_once function");
        let run_body = &run_tail[..tick_start];
        assert!(run_body.contains("interval.tick()"));
        assert!(run_body.contains("shutdown_rx.changed()"));
        assert!(run_body.contains("self.tick_once().await;"));

        let tick_tail = &run_tail[tick_start..];
        let tick_end = tick_tail
            .find("async fn observe_node_rehome_outcomes")
            .expect("observe hook helper");
        let tick_body = &tick_tail[..tick_end];
        let ordered = [
            "self.drain_pending_agent_cancels().await",
            "self.drain_pending_core_cleanup().await",
            "self.drain_pending_core_cancels().await",
            "self.reap_stuck_migrations().await",
            "self.observe_node_rehome_outcomes().await",
            "self.release_orphaned_handoff_tickets_lane_aware().await",
        ];
        let mut cursor = 0usize;
        for needle in ordered {
            let offset = tick_body[cursor..]
                .find(needle)
                .unwrap_or_else(|| panic!("missing {needle} in tick_once order"));
            cursor += offset + needle.len();
        }
    }
}
