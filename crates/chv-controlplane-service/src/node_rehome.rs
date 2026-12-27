use crate::audit_coupling::AdoptedAudit;
use crate::error::ControlPlaneServiceError;
use crate::lifecycle::LifecycleServiceImplementation;
use chv_controlplane_store::{
    AddNodeRehomePlanEntryInput, AuditLogInsert, AuditOutboxInsert, BindNodeRehomeMigrationInput,
    BlockNodeRehomeEntryInput, CancelNodeRehomeEntryInput, CompleteNodeRehomePlanInput,
    ConvergeNodeRehomeEntryInput, CreateNodeRehomePlanInput,
    MarkNodeRehomeEntryNeedsAttentionInput, MigrationRecord, MigrationRepository,
    NodeDrainIntentInput, NodeEmptyProofInput, NodeRehomeConvergenceCandidate,
    NodeRehomeConvergenceCursor, NodeRehomeEntryState, NodeRehomePlanEntryCursor,
    NodeRehomePlanEntryRow, NodeRehomePlanListCursor, NodeRehomePlanRow, NodeRehomePlanState,
    NodeRehomeRepository, StartNodeRehomeEntryPreflightInput, StoreError, AUDIT_ANONYMOUS_ACTOR_ID,
    AUDIT_ANONYMOUS_ROLE, AUDIT_ANONYMOUS_USERNAME, AUDIT_OUTCOME_FAILED, AUDIT_OUTCOME_SUCCESS,
    DESIRED_GENERATION_AUTO,
};
use chv_controlplane_types::domain::{Generation, NodeId, OperationId, ResourceId, ResourceKind};
use control_plane_node_api::control_plane_node_api as proto;
use std::sync::atomic::AtomicBool;

const REHOME_SERVICE_PATH: &str = "chv.controlplane.node.v1.LifecycleService";
const REHOME_AUDIT_OBJECT_LIMIT: usize = 500;
const CONVERGENCE_CANDIDATE_PAGE_SIZE: i64 = 500;
const UNRESOLVED_PLAN_PAGE_SIZE: i64 = 200;
const PLAN_ENTRY_PAGE_SIZE: i64 = 200;

/// Summary of one bounded re-home service tick.
#[derive(Debug, Clone, Default)]
pub struct NodeRehomeTickReport {
    pub observed_entries: usize,
    pub converged_entries: usize,
    pub driven_entries: usize,
    pub blocked_entries: usize,
    pub completed_plans: usize,
    pub reconciled_bindings: usize,
    pub errors: usize,
}

/// Frozen P7-6 control-plane re-home service.
#[derive(Clone)]
pub struct NodeRehomeService {
    lifecycle: LifecycleServiceImplementation,
}

impl NodeRehomeService {
    pub fn new(lifecycle: LifecycleServiceImplementation) -> Self {
        Self { lifecycle }
    }

    /// Converge durable plan entries from persisted migration/P7-5 evidence,
    /// reconcile interrupted bindings, and complete plans only with a fresh
    /// node-empty proof. Never changes node desired state.
    pub async fn observe_outcomes(
        &self,
        now_ms: i64,
    ) -> Result<NodeRehomeTickReport, ControlPlaneServiceError> {
        let pool = self.lifecycle.rehome_pool();
        let repo = NodeRehomeRepository::new(pool.clone());
        let migrations = MigrationRepository::new(pool.clone());
        let mut report = NodeRehomeTickReport::default();

        // Actionable-only bounded pagination: Pending/Blocked waiting sets are
        // excluded by the store query and can never starve convergence work.
        // Convergence can advance `entry.updated_at` while leaving an entry
        // actionable, so later pages of the same tick may see it again; process
        // each `(plan_id, vm_id)` at most once per tick and keep the reported
        // observed count truthful.
        let mut observed_candidates: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        let mut convergence_cursor: Option<NodeRehomeConvergenceCursor> = None;
        loop {
            let page = repo
                .list_actionable_convergence_candidates_page(
                    convergence_cursor.as_ref(),
                    CONVERGENCE_CANDIDATE_PAGE_SIZE,
                )
                .await?;
            if page.is_empty() {
                break;
            }
            let page_len = page.len();
            if let Some(last) = page.last() {
                convergence_cursor = Some(NodeRehomeConvergenceCursor {
                    entry_updated_at: last.entry_updated_at.clone(),
                    plan_id: last.plan_id.clone(),
                    vm_id: last.vm_id.clone(),
                });
            }
            for candidate in page {
                if !observed_candidates.insert((candidate.plan_id.clone(), candidate.vm_id.clone()))
                {
                    continue;
                }
                if candidate.entry_state == "Preflighting" {
                    report.observed_entries += 1;
                    self.reconcile_preflighting_entry(&repo, &migrations, &candidate, &mut report)
                        .await?;
                    continue;
                }
                report.observed_entries += 1;
                self.converge_candidate(&repo, &candidate, &mut report)
                    .await?;
            }
            if page_len < CONVERGENCE_CANDIDATE_PAGE_SIZE as usize {
                break;
            }
        }

        // Complete settled Active/Blocked plans with fresh node-empty proof.
        // Both plan and per-plan entry scans are bounded pages with stable
        // cursors and propagate store errors instead of swallowing them.
        let mut plan_cursor: Option<NodeRehomePlanListCursor> = None;
        loop {
            let page = repo
                .list_unresolved_plans_page(plan_cursor.as_ref(), UNRESOLVED_PLAN_PAGE_SIZE)
                .await?;
            if page.is_empty() {
                break;
            }
            let page_len = page.len();
            if let Some(last) = page.last() {
                plan_cursor = Some(NodeRehomePlanListCursor {
                    updated_at: last.updated_at.clone(),
                    plan_id: last.plan_id.clone(),
                });
            }
            for plan in page {
                let state = plan.state_enum()?;
                if !matches!(
                    state,
                    NodeRehomePlanState::Active | NodeRehomePlanState::Blocked
                ) {
                    continue;
                }
                let entries = self
                    .load_entries_for_plan_paged(&repo, &plan.plan_id)
                    .await?;
                let settled = entries
                    .iter()
                    .all(|entry| matches!(entry.state.as_str(), "Completed" | "Cancelled"));
                if !settled {
                    continue;
                }
                if self.try_complete_plan(&repo, &plan, &entries).await? {
                    report.completed_plans += 1;
                }
            }
            if page_len < UNRESOLVED_PLAN_PAGE_SIZE as usize {
                break;
            }
        }
        tracing::debug!(
            now_ms,
            observed = report.observed_entries,
            converged = report.converged_entries,
            completed = report.completed_plans,
            "node re-home observation tick"
        );
        Ok(report)
    }

    /// Observe first, then drive at most one eligible Pending entry per Active
    /// plan through strict preflight and atomic P7-5 Core admission + binding.
    ///
    /// Error-return choice: per-plan failures (including per-plan entry scans
    /// and `drive_entry` errors) are logged, counted in `report.errors`, and do
    /// not stop other plans; the scanned pages return `Ok(report)`. Only a
    /// failure to observe outcomes or fetch the next plan page is returned as
    /// `Err`, because the bounded scan itself would no longer be trustworthy.
    pub async fn drive_plans(
        &self,
        now_ms: i64,
    ) -> Result<NodeRehomeTickReport, ControlPlaneServiceError> {
        let mut report = self.observe_outcomes(now_ms).await?;
        let pool = self.lifecycle.rehome_pool();
        let repo = NodeRehomeRepository::new(pool);
        let mut plan_cursor: Option<NodeRehomePlanListCursor> = None;
        loop {
            let page = repo
                .list_unresolved_plans_page(plan_cursor.as_ref(), UNRESOLVED_PLAN_PAGE_SIZE)
                .await?;
            if page.is_empty() {
                break;
            }
            let page_len = page.len();
            if let Some(last) = page.last() {
                plan_cursor = Some(NodeRehomePlanListCursor {
                    updated_at: last.updated_at.clone(),
                    plan_id: last.plan_id.clone(),
                });
            }
            for plan in page {
                if let Err(error) = self.drive_plan(&repo, &plan, now_ms, &mut report).await {
                    report.errors += 1;
                    tracing::warn!(
                        node_id = %plan.node_id,
                        plan_id = %plan.plan_id,
                        error = %error,
                        "node re-home plan drive failed; continuing with remaining plans"
                    );
                }
            }
            if page_len < UNRESOLVED_PLAN_PAGE_SIZE as usize {
                break;
            }
        }
        Ok(report)
    }

    async fn drive_plan(
        &self,
        repo: &NodeRehomeRepository,
        plan: &NodeRehomePlanRow,
        now_ms: i64,
        report: &mut NodeRehomeTickReport,
    ) -> Result<(), ControlPlaneServiceError> {
        let state = plan.state_enum()?;
        if state != NodeRehomePlanState::Active {
            return Ok(());
        }
        let entries = self
            .load_entries_for_plan_paged(repo, &plan.plan_id)
            .await?;
        if entries.iter().any(|entry| {
            matches!(
                entry.state.as_str(),
                "Preflighting" | "Migrating" | "NeedsAttention"
            ) || entry
                .state_enum()
                .is_ok_and(|s| s == NodeRehomeEntryState::NeedsAttention)
        }) {
            return Ok(());
        }
        let mut pending: Vec<NodeRehomePlanEntryRow> = entries
            .into_iter()
            .filter(|entry| entry.state == "Pending")
            .collect();
        pending.sort_by(|left, right| left.vm_id.cmp(&right.vm_id));
        let Some(entry) = pending.into_iter().next() else {
            return Ok(());
        };
        self.drive_entry(repo, plan, &entry, now_ms, report).await
    }

    async fn load_entries_for_plan_paged(
        &self,
        repo: &NodeRehomeRepository,
        plan_id: &str,
    ) -> Result<Vec<NodeRehomePlanEntryRow>, ControlPlaneServiceError> {
        let mut entries = Vec::new();
        let mut cursor: Option<NodeRehomePlanEntryCursor> = None;
        loop {
            let page = repo
                .list_entries_for_plan_page(plan_id, cursor.as_ref(), PLAN_ENTRY_PAGE_SIZE)
                .await?;
            if page.is_empty() {
                break;
            }
            let page_len = page.len();
            if let Some(last) = page.last() {
                cursor = Some(NodeRehomePlanEntryCursor {
                    created_at: last.created_at.clone(),
                    vm_id: last.vm_id.clone(),
                });
            }
            entries.extend(page);
            if page_len < PLAN_ENTRY_PAGE_SIZE as usize {
                break;
            }
        }
        Ok(entries)
    }

    async fn converge_candidate(
        &self,
        repo: &NodeRehomeRepository,
        candidate: &NodeRehomeConvergenceCandidate,
        report: &mut NodeRehomeTickReport,
    ) -> Result<(), ControlPlaneServiceError> {
        let mut current = candidate.clone();
        for attempt in 1..=3 {
            let candidate = &current;
            let audit_row = rehome_audit(
                "node_rehome.converge_entry",
                &candidate.plan_id,
                Some(&format!("plan:{}", candidate.plan_id)),
                Some(serde_json::json!({
                    "node_id": candidate.node_id,
                    "plan_id": candidate.plan_id,
                    "vm_id": candidate.vm_id,
                    "migration_id": candidate.migration_id,
                    "destination_node_id": candidate.destination_node_id,
                    "generation": candidate.entry_generation,
                })),
                AUDIT_OUTCOME_SUCCESS,
            );
            let outcome = repo
                .converge_entry_from_migration(
                    &ConvergeNodeRehomeEntryInput {
                        plan_id: candidate.plan_id.clone(),
                        vm_id: candidate.vm_id.clone(),
                        expected_entry_generation: candidate.entry_generation,
                        expected_plan_generation: candidate.plan_generation,
                        actor: Some("reconcile".to_string()),
                    },
                    Some(&audit_row),
                )
                .await;
            match outcome {
                Ok(outcome) => {
                    if outcome.mutated {
                        report.converged_entries += 1;
                        tracing::info!(
                            node_id = %candidate.node_id,
                            plan_id = %candidate.plan_id,
                            vm_id = %candidate.vm_id,
                            migration_id = ?candidate.migration_id,
                            destination = ?candidate.destination_node_id,
                            refusal_code = ?outcome.entry.refusal_code,
                            generation = outcome.entry.generation,
                            state = %outcome.entry.state,
                            "node re-home entry converged"
                        );
                    }
                    return Ok(());
                }
                Err(StoreError::StaleVersion { .. }) if attempt < 3 => {
                    if let Some(entry) =
                        repo.get_entry(&candidate.plan_id, &candidate.vm_id).await?
                    {
                        if !matches!(entry.state.as_str(), "Migrating" | "NeedsAttention") {
                            return Ok(());
                        }
                        let Some(plan) = repo.get_plan(&candidate.plan_id).await? else {
                            return Ok(());
                        };
                        current = NodeRehomeConvergenceCandidate {
                            plan_generation: plan.generation,
                            entry_generation: entry.generation,
                            entry_state: entry.state.clone(),
                            ..candidate.clone()
                        };
                        continue;
                    }
                    return Ok(());
                }
                Err(StoreError::StaleVersion { .. }) => {
                    report.errors += 1;
                    return Ok(());
                }
                Err(StoreError::Conflict { reason, .. }) => {
                    tracing::warn!(
                        plan_id = %candidate.plan_id,
                        vm_id = %candidate.vm_id,
                        error = %reason,
                        "node re-home convergence refused by current state"
                    );
                    return Ok(());
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    async fn reconcile_preflighting_entry(
        &self,
        repo: &NodeRehomeRepository,
        migrations: &MigrationRepository,
        candidate: &NodeRehomeConvergenceCandidate,
        report: &mut NodeRehomeTickReport,
    ) -> Result<(), ControlPlaneServiceError> {
        let Some(entry) = repo.get_entry(&candidate.plan_id, &candidate.vm_id).await? else {
            return Ok(());
        };
        if entry.state != "Preflighting" {
            return Ok(());
        }
        let op_id_owned = deterministic_migration_operation_id(
            &candidate.plan_id,
            &candidate.vm_id,
            entry.generation,
        );
        let op_id = op_id_owned.as_str();
        let migration_id = format!("mig-{op_id}");
        let migration = migrations.get(&migration_id).await?;
        let Some(migration) = migration else {
            // Crash before admission journaled anything: never leave an orphan
            // Preflighting reservation. Block it deterministically so the plan
            // can be inspected/resolved.
            let audit_row = rehome_audit(
                "node_rehome.preflight_interrupted",
                &candidate.plan_id,
                Some(op_id),
                Some(serde_json::json!({
                    "node_id": candidate.node_id,
                    "plan_id": candidate.plan_id,
                    "operation_id": op_id,
                    "vm_id": candidate.vm_id,
                    "refusal_code": "MIGRATION_PRECONDITION_FAILED",
                    "generation": entry.generation,
                })),
                AUDIT_OUTCOME_FAILED,
            );
            match repo
                .block_entry(
                    &BlockNodeRehomeEntryInput {
                        plan_id: candidate.plan_id.clone(),
                        vm_id: candidate.vm_id.clone(),
                        expected_generation: entry.generation,
                        refusal_code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                        refusal_reason: "re-home preflight reservation was interrupted before \
                                          Core migration admission; failing closed"
                            .to_string(),
                        actor: Some("reconcile".to_string()),
                    },
                    Some(&audit_row),
                )
                .await
            {
                Ok(row) => {
                    report.blocked_entries += 1;
                    tracing::warn!(
                        node_id = %candidate.node_id,
                        plan_id = %candidate.plan_id,
                        vm_id = %candidate.vm_id,
                        operation_id = %op_id,
                        generation = row.generation,
                        "blocked interrupted re-home preflight reservation"
                    );
                }
                Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => {}
                Err(error) => return Err(error.into()),
            }
            return Ok(());
        };

        if migration.vm_id != candidate.vm_id
            || migration.source_node_id != candidate.node_id
            || migration.operation_id != op_id
        {
            self.park_bind_failure(
                repo,
                &candidate.plan_id,
                &entry,
                op_id,
                &migration_id,
                "MIGRATION_BIND_FAILED",
                "persisted Core migration identity does not match the re-home entry",
                report,
            )
            .await?;
            return Ok(());
        }
        if matches!(
            migration.phase.as_str(),
            "Completed" | "Failed" | "RolledBack" | "NeedsAttention"
        ) {
            self.park_bind_failure(
                repo,
                &candidate.plan_id,
                &entry,
                op_id,
                &migration_id,
                "MIGRATION_POST_SEND_AMBIGUOUS",
                "Core migration reached a terminal state before the re-home entry bound its \
                 fences; explicit operator inspection is required",
                report,
            )
            .await?;
            return Ok(());
        }
        match self
            .bind_entry_to_migration(
                repo,
                &candidate.plan_id,
                &candidate.vm_id,
                &entry,
                &migration,
            )
            .await
        {
            Ok(_) => {
                report.reconciled_bindings += 1;
                tracing::info!(
                    node_id = %candidate.node_id,
                    plan_id = %candidate.plan_id,
                    vm_id = %candidate.vm_id,
                    migration_id = %migration_id,
                    operation_id = %op_id,
                    destination = %migration.destination_node_id,
                    generation = entry.generation,
                    "reconciled unbound re-home Core migration"
                );
            }
            Err(StoreError::StaleVersion { .. }) => {}
            Err(error @ (StoreError::Conflict { .. } | StoreError::NotFound { .. }))
                if matches!(
                    repo.get_entry(&candidate.plan_id, &candidate.vm_id).await?,
                    Some(current)
                        if current.migration_id.as_deref() == Some(migration_id.as_str())
                            && matches!(
                                current.state.as_str(),
                                "Migrating" | "NeedsAttention" | "Completed"
                            )
                ) =>
            {
                let _ = error;
                // A concurrent reconciler/tick already bound this exact
                // migration. Never cancel a bound attempt.
                return Ok(());
            }
            Err(StoreError::Conflict { reason, .. }) => {
                self.cancel_unbound_migration_if_safe(repo, &migration_id)
                    .await?;
                if let Some(current) = repo.get_entry(&candidate.plan_id, &candidate.vm_id).await? {
                    if current.state == "Preflighting" {
                        self.park_bind_failure(
                            repo,
                            &candidate.plan_id,
                            &current,
                            op_id,
                            &migration_id,
                            "MIGRATION_BIND_FAILED",
                            &format!("cannot bind admitted Core migration: {reason}"),
                            report,
                        )
                        .await?;
                    }
                }
            }
            Err(StoreError::NotFound { entity, id }) => {
                self.cancel_unbound_migration_if_safe(repo, &migration_id)
                    .await?;
                if let Some(current) = repo.get_entry(&candidate.plan_id, &candidate.vm_id).await? {
                    if current.state == "Preflighting" {
                        self.park_bind_failure(
                            repo,
                            &candidate.plan_id,
                            &current,
                            op_id,
                            &migration_id,
                            "MIGRATION_BIND_FAILED",
                            &format!("cannot bind admitted Core migration: missing {entity} {id}"),
                            report,
                        )
                        .await?;
                    }
                }
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    /// Request cancellation of an admitted but unbound Core migration only.
    /// Bound `Migrating`/`NeedsAttention`/`Completed` attempts are never
    /// cancelled here; P7-5 cancel semantics handle pre-/post-send boundaries.
    async fn cancel_unbound_migration_if_safe(
        &self,
        repo: &NodeRehomeRepository,
        migration_id: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        let bound: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM node_rehome_plan_entries \
             WHERE migration_id = ? AND state IN ('Migrating', 'NeedsAttention', 'Completed') \
             LIMIT 1",
        )
        .bind(migration_id)
        .fetch_optional(repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to check whether migration {migration_id} is bound before cancel: {e}"
            ))
        })?;
        if bound.is_some() {
            return Ok(());
        }
        if let Err(error) =
            crate::migration::request_migration_cancel(repo.pool(), migration_id).await
        {
            tracing::warn!(
                migration_id = %migration_id,
                error = %error,
                "failed to request cancellation of unbound re-home Core migration"
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn park_bind_failure(
        &self,
        repo: &NodeRehomeRepository,
        plan_id: &str,
        entry: &NodeRehomePlanEntryRow,
        op_id: &str,
        migration_id: &str,
        code: &str,
        reason: &str,
        report: &mut NodeRehomeTickReport,
    ) -> Result<(), ControlPlaneServiceError> {
        let Some(plan) = repo.get_plan(plan_id).await? else {
            return Ok(());
        };
        let audit_row = rehome_audit(
            "node_rehome.entry_needs_attention",
            plan_id,
            Some(op_id),
            Some(serde_json::json!({
                "node_id": plan.node_id,
                "plan_id": plan_id,
                "operation_id": op_id,
                "vm_id": entry.vm_id,
                "migration_id": migration_id,
                "destination_node_id": entry.destination_node_id,
                "refusal_code": code,
                "generation": entry.generation,
            })),
            AUDIT_OUTCOME_FAILED,
        );
        match repo
            .mark_entry_needs_attention(
                &MarkNodeRehomeEntryNeedsAttentionInput {
                    plan_id: plan_id.to_string(),
                    vm_id: entry.vm_id.clone(),
                    expected_entry_generation: entry.generation,
                    expected_plan_generation: plan.generation,
                    refusal_code: Some(code.to_string()),
                    refusal_reason: reason.to_string(),
                    actor: Some("reconcile".to_string()),
                },
                Some(&audit_row),
            )
            .await
        {
            Ok(outcome) => {
                report.errors += 1;
                tracing::warn!(
                    node_id = %plan.node_id,
                    plan_id = %plan_id,
                    vm_id = %entry.vm_id,
                    migration_id = %migration_id,
                    destination = ?entry.destination_node_id,
                    refusal_code = code,
                    generation = outcome.entry.generation,
                    "re-home binding failed; entry parked NeedsAttention"
                );
            }
            Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    async fn bind_entry_to_migration(
        &self,
        repo: &NodeRehomeRepository,
        plan_id: &str,
        vm_id: &str,
        entry: &NodeRehomePlanEntryRow,
        migration: &MigrationRecord,
    ) -> Result<NodeRehomePlanEntryRow, StoreError> {
        let placement_generation = migration.core_placement_generation.unwrap_or(0);
        let source_expected = migration.source_expected_vm_version.unwrap_or(0);
        let destination_expected = migration.destination_expected_vm_version.unwrap_or(0);
        let handoff_epoch = migration.core_handoff_epoch.unwrap_or(0);
        let audit_row = rehome_audit(
            "node_rehome.bind_migration",
            plan_id,
            Some(&migration.operation_id),
            Some(serde_json::json!({
                "plan_id": plan_id,
                "vm_id": vm_id,
                "operation_id": migration.operation_id,
                "migration_id": migration.migration_id,
                "destination_node_id": migration.destination_node_id,
                "generation": entry.generation,
                "placement_generation": placement_generation,
            })),
            AUDIT_OUTCOME_SUCCESS,
        );
        repo.bind_entry_migration(
            &BindNodeRehomeMigrationInput {
                plan_id: plan_id.to_string(),
                vm_id: vm_id.to_string(),
                expected_generation: entry.generation,
                destination_node_id: migration.destination_node_id.clone(),
                migration_id: migration.migration_id.clone(),
                operation_id: migration.operation_id.clone(),
                placement_generation,
                source_expected_vm_version: source_expected,
                destination_expected_vm_version: destination_expected,
                handoff_epoch,
                preflight_report_json: migration.preflight_report_json.clone(),
                actor: Some("reconcile".to_string()),
            },
            Some(&audit_row),
        )
        .await
    }

    async fn drive_entry(
        &self,
        repo: &NodeRehomeRepository,
        plan: &NodeRehomePlanRow,
        entry: &NodeRehomePlanEntryRow,
        now_ms: i64,
        report: &mut NodeRehomeTickReport,
    ) -> Result<(), ControlPlaneServiceError> {
        let started = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: plan.plan_id.clone(),
                    vm_id: entry.vm_id.clone(),
                    expected_generation: entry.generation,
                    actor: Some("reconcile".to_string()),
                },
                Some(&rehome_audit(
                    "node_rehome.preflight_started",
                    &plan.plan_id,
                    plan.operation_id.as_deref(),
                    Some(serde_json::json!({
                        "node_id": plan.node_id,
                        "plan_id": plan.plan_id,
                        "vm_id": entry.vm_id,
                        "generation": entry.generation,
                        "target_node_id": plan.target_node_id,
                    })),
                    AUDIT_OUTCOME_SUCCESS,
                )),
            )
            .await;
        let preflighting = match started {
            Ok(row) => row,
            Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        report.driven_entries += 1;

        let decision = crate::node_rehome_preflight::evaluate_rehome_preflight(
            &self.lifecycle.rehome_pool(),
            self.lifecycle.rehome_migration_network_cidr(),
            self.lifecycle.rehome_migration_tls_policy(),
            &crate::node_rehome_preflight::RehomePreflightInput {
                vm_id: entry.vm_id.clone(),
                source_node_id: plan.node_id.clone(),
                explicit_target_node_id: plan.target_node_id.clone(),
                now_ms,
            },
        )
        .await;
        let decision = match decision {
            Ok(decision) => decision,
            Err(error) => {
                let (code, reason) = match error {
                    chv_errors::ChvError::Precondition { code, reason } => (code, reason),
                    other => (
                        "MIGRATION_PRECONDITION_FAILED".to_string(),
                        other.to_string(),
                    ),
                };
                self.block_preflighting(repo, plan, &preflighting, &code, &reason, report)
                    .await?;
                return Ok(());
            }
        };
        if !decision.eligible {
            let code = decision
                .refusal_code
                .unwrap_or_else(|| "MIGRATION_PRECONDITION_FAILED".to_string());
            let reason = decision
                .refusal_message
                .unwrap_or_else(|| "strict re-home preflight refused this VM".to_string());
            self.block_preflighting(repo, plan, &preflighting, &code, &reason, report)
                .await?;
            return Ok(());
        }
        let Some(destination_node_id) = decision.destination_node_id else {
            self.block_preflighting(
                repo,
                plan,
                &preflighting,
                "PLACEMENT_UNSATISFIABLE",
                "strict re-home preflight returned no destination",
                report,
            )
            .await?;
            return Ok(());
        };

        // Re-validate the plan/entry reservation immediately before admission:
        // a concurrent cancel/park must never journal a migration for a
        // cancelled or superseded entry.
        let Some(plan_now) = repo.get_plan(&plan.plan_id).await? else {
            return Ok(());
        };
        let Some(entry_now) = repo.get_entry(&plan.plan_id, &entry.vm_id).await? else {
            return Ok(());
        };
        if entry_now.state != "Preflighting" || entry_now.generation != preflighting.generation {
            return Ok(());
        }
        let plan_state = plan_now.state_enum()?;
        if plan_state != NodeRehomePlanState::Active {
            if plan_state.is_terminal() {
                // cancel_plan atomically cancels Preflighting entries; a
                // terminal plan must never admit a new migration.
                return Ok(());
            }
            self.block_preflighting(
                repo,
                &plan_now,
                &entry_now,
                "DRAIN_BLOCKED",
                "re-home plan is no longer Active; explicit operator resume is required",
                report,
            )
            .await?;
            return Ok(());
        }

        let token = admission_token(&plan.plan_id, &entry.vm_id, preflighting.generation);
        let operation_id = deterministic_migration_operation_id(
            &plan.plan_id,
            &entry.vm_id,
            preflighting.generation,
        );
        let expected_migration_id = format!("mig-{operation_id}");
        let pool = self.lifecycle.rehome_pool();
        let migrations = MigrationRepository::new(pool.clone());
        let correlation = format!(
            "source={}:dest={}:mode=shared_storage_memory",
            plan.node_id, destination_node_id
        );
        let admission_meta = proto::RequestMeta {
            operation_id: token,
            requested_by: plan.requested_by.clone().unwrap_or_default(),
            target_node_id: String::new(),
            desired_state_version: DESIRED_GENERATION_AUTO.to_string(),
            request_unix_ms: now_ms,
        };
        let admission_audit = rehome_audit(
            "node_rehome.migration_admitted",
            &plan.plan_id,
            Some(operation_id.as_str()),
            Some(serde_json::json!({
                "node_id": plan.node_id,
                "plan_id": plan.plan_id,
                "operation_id": operation_id.as_str(),
                "vm_id": entry.vm_id,
                "destination_node_id": destination_node_id,
                "generation": preflighting.generation,
            })),
            AUDIT_OUTCOME_SUCCESS,
        );
        let committed = AtomicBool::new(false);
        let adopted_admission = AdoptedAudit::new(&admission_audit, &committed);
        let node_id = NodeId::new(plan.node_id.clone()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid plan source node id: {e}"))
        })?;
        let vm_id = ResourceId::new(entry.vm_id.clone()).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid vm_id: {e}"))
        })?;
        let outcome = match self
            .lifecycle
            .admit_rehome_core_migration(
                &admission_meta,
                node_id,
                &vm_id,
                &plan.node_id,
                &destination_node_id,
                operation_id.clone(),
                correlation,
                Some(&adopted_admission),
            )
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                let (code, reason) = match &error {
                    ControlPlaneServiceError::ClusterApi { code, message, .. } => {
                        (code.clone(), message.clone())
                    }
                    other => (
                        "MIGRATION_PRECONDITION_FAILED".to_string(),
                        other.to_string(),
                    ),
                };
                // The admission transaction is atomic, but re-check the
                // deterministic migration id before failing closed so an
                // ambiguous post-commit error reconciles/binds the persisted
                // migration instead of leaving it orphaned or blocking a
                // journaled attempt.
                let persisted = migrations.get(&expected_migration_id).await?;
                if let Some(migration) = persisted.filter(|migration| {
                    migration.vm_id == entry.vm_id
                        && migration.source_node_id == plan.node_id
                        && migration.operation_id == operation_id.as_str()
                }) {
                    let candidate = NodeRehomeConvergenceCandidate {
                        plan_id: plan.plan_id.clone(),
                        node_id: plan.node_id.clone(),
                        plan_state: plan.state.clone(),
                        plan_generation: plan.generation,
                        vm_id: entry.vm_id.clone(),
                        entry_state: preflighting.state.clone(),
                        entry_generation: preflighting.generation,
                        migration_id: Some(migration.migration_id.clone()),
                        destination_node_id: Some(migration.destination_node_id.clone()),
                        entry_updated_at: preflighting.updated_at.clone(),
                    };
                    self.reconcile_preflighting_entry(repo, &migrations, &candidate, report)
                        .await?;
                    return Ok(());
                }
                self.block_preflighting(repo, plan, &preflighting, &code, &reason, report)
                    .await?;
                return Ok(());
            }
        };

        let migration = match migrations.get(&outcome.migration_id).await? {
            Some(row) => row,
            None => {
                self.cancel_unbound_migration_if_safe(repo, &outcome.migration_id)
                    .await?;
                self.park_bind_failure(
                    repo,
                    &plan.plan_id,
                    &preflighting,
                    outcome.operation_id.as_str(),
                    &outcome.migration_id,
                    "MIGRATION_BIND_FAILED",
                    "admitted Core migration row disappeared before binding",
                    report,
                )
                .await?;
                return Ok(());
            }
        };
        match self
            .bind_entry_to_migration(repo, &plan.plan_id, &entry.vm_id, &preflighting, &migration)
            .await
        {
            Ok(bound) => {
                tracing::info!(
                    node_id = %plan.node_id,
                    plan_id = %plan.plan_id,
                    operation_id = %bound.operation_id.as_deref().unwrap_or(""),
                    vm_id = %entry.vm_id,
                    migration_id = %outcome.migration_id,
                    destination = %outcome.destination_node_id,
                    generation = bound.generation,
                    "re-home Core migration admitted and bound"
                );
            }
            Err(error) => {
                let current = repo.get_entry(&plan.plan_id, &entry.vm_id).await?;
                let already_bound_same = current.as_ref().is_some_and(|current| {
                    current.migration_id.as_deref() == Some(outcome.migration_id.as_str())
                        && matches!(
                            current.state.as_str(),
                            "Migrating" | "NeedsAttention" | "Completed"
                        )
                });
                if !already_bound_same {
                    self.cancel_unbound_migration_if_safe(repo, &outcome.migration_id)
                        .await?;
                }
                if let Some(current) = current {
                    if current.state == "Preflighting" {
                        if let Some(plan_now) = repo.get_plan(&plan.plan_id).await? {
                            if plan_now.state_enum()?.is_terminal() {
                                // cancel_plan atomically cancels Preflighting
                                // entries; do not leave NeedsAttention under a
                                // terminal plan if a racing edge is observed.
                                let audit_row = rehome_audit(
                                    "node_rehome.entry_cancelled",
                                    &plan.plan_id,
                                    Some(outcome.operation_id.as_str()),
                                    Some(serde_json::json!({
                                        "node_id": plan.node_id,
                                        "plan_id": plan.plan_id,
                                        "vm_id": entry.vm_id,
                                        "migration_id": outcome.migration_id,
                                        "destination_node_id": outcome.destination_node_id,
                                        "refusal_code": "MIGRATION_BIND_FAILED",
                                        "generation": current.generation,
                                    })),
                                    AUDIT_OUTCOME_FAILED,
                                );
                                let _ = repo
                                    .cancel_entry(
                                        &CancelNodeRehomeEntryInput {
                                            plan_id: plan.plan_id.clone(),
                                            vm_id: entry.vm_id.clone(),
                                            expected_generation: current.generation,
                                            reason: format!(
                                                "plan reached {} before migration binding: {error}",
                                                plan_now.state
                                            ),
                                            actor: Some("reconcile".to_string()),
                                        },
                                        Some(&audit_row),
                                    )
                                    .await;
                            } else {
                                self.park_bind_failure(
                                    repo,
                                    &plan.plan_id,
                                    &current,
                                    outcome.operation_id.as_str(),
                                    &outcome.migration_id,
                                    "MIGRATION_BIND_FAILED",
                                    &format!("Core migration bind failed: {error}"),
                                    report,
                                )
                                .await?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn block_preflighting(
        &self,
        repo: &NodeRehomeRepository,
        plan: &NodeRehomePlanRow,
        entry: &NodeRehomePlanEntryRow,
        code: &str,
        reason: &str,
        report: &mut NodeRehomeTickReport,
    ) -> Result<(), ControlPlaneServiceError> {
        let audit_row = rehome_audit(
            "node_rehome.preflight_blocked",
            &plan.plan_id,
            plan.operation_id.as_deref(),
            Some(serde_json::json!({
                "node_id": plan.node_id,
                "plan_id": plan.plan_id,
                "vm_id": entry.vm_id,
                "destination_node_id": entry.destination_node_id,
                "refusal_code": code,
                "generation": entry.generation,
            })),
            AUDIT_OUTCOME_FAILED,
        );
        match repo
            .block_entry(
                &BlockNodeRehomeEntryInput {
                    plan_id: plan.plan_id.clone(),
                    vm_id: entry.vm_id.clone(),
                    expected_generation: entry.generation,
                    refusal_code: code.to_string(),
                    refusal_reason: reason.to_string(),
                    actor: Some("reconcile".to_string()),
                },
                Some(&audit_row),
            )
            .await
        {
            Ok(row) => {
                report.blocked_entries += 1;
                tracing::info!(
                    node_id = %plan.node_id,
                    plan_id = %plan.plan_id,
                    vm_id = %entry.vm_id,
                    destination = ?entry.destination_node_id,
                    refusal_code = code,
                    generation = row.generation,
                    "re-home preflight refused entry; VM left running"
                );
            }
            Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    async fn try_complete_plan(
        &self,
        repo: &NodeRehomeRepository,
        plan: &NodeRehomePlanRow,
        entries: &[NodeRehomePlanEntryRow],
    ) -> Result<bool, ControlPlaneServiceError> {
        let node_id = NodeId::new(plan.node_id.clone()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid plan node id: {e}"))
        })?;
        let lifecycle_row = self
            .lifecycle
            .rehome_node_repo()
            .get_node_lifecycle(&node_id)
            .await?;
        if lifecycle_row.is_removed()
            || !lifecycle_row.desired_state.eq_ignore_ascii_case("Draining")
        {
            return Ok(false);
        }
        let workloads = self
            .lifecycle
            .rehome_node_repo()
            .list_node_workloads(&node_id)
            .await?;
        let may_run = workloads
            .iter()
            .filter(|row| LifecycleServiceImplementation::workload_may_run(row))
            .count();
        if may_run != 0 {
            return Ok(false);
        }
        let observed_at_ms = chv_common::now_unix_ms();
        let evidence = serde_json::json!({
            "schema": "node_rehome_node_empty_proof_v1",
            "node_id": plan.node_id,
            "plan_id": plan.plan_id,
            "observed_at_ms": observed_at_ms,
            "desired_state": lifecycle_row.desired_state,
            "may_run_workloads": may_run,
            "entries": entries.iter().map(|entry| serde_json::json!({
                "vm_id": entry.vm_id,
                "state": entry.state,
                "destination_node_id": entry.destination_node_id,
                "migration_id": entry.migration_id,
            })).collect::<Vec<_>>(),
        });
        let evidence_json = serde_json::to_string(&evidence).map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to serialize node-empty proof evidence: {e}"
            ))
        })?;
        let expected_state = plan.state_enum()?;
        let audit_row = rehome_audit(
            "node_rehome.plan_completed",
            &plan.plan_id,
            plan.operation_id.as_deref(),
            Some(serde_json::json!({
                "node_id": plan.node_id,
                "plan_id": plan.plan_id,
                "generation": plan.generation,
                "observed_at_ms": observed_at_ms,
                "may_run_workloads": may_run,
                "result": "completed",
            })),
            AUDIT_OUTCOME_SUCCESS,
        );
        match repo
            .complete_plan(
                &CompleteNodeRehomePlanInput {
                    plan_id: plan.plan_id.clone(),
                    expected_state,
                    expected_generation: plan.generation,
                    proof: NodeEmptyProofInput {
                        observed_at_ms,
                        evidence_json,
                    },
                    actor: Some("reconcile".to_string()),
                },
                Some(&audit_row),
            )
            .await
        {
            Ok(_) => {
                let duration_secs = elapsed_plan_seconds(plan);
                metrics::histogram!(
                    "chv_cluster_drain_duration_seconds",
                    "result" => "success"
                )
                .record(duration_secs);
                tracing::info!(
                    node_id = %plan.node_id,
                    plan_id = %plan.plan_id,
                    operation_id = %plan.operation_id.as_deref().unwrap_or(""),
                    generation = plan.generation,
                    observed_at_ms,
                    "node re-home plan completed with fresh node-empty proof"
                );
                Ok(true)
            }
            Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

/// Core-managed `DrainNode` path. Legacy/missing authority never reaches this.
pub(crate) async fn handle_core_managed_drain(
    lifecycle: &LifecycleServiceImplementation,
    meta: &proto::RequestMeta,
    node_id: &NodeId,
    lifecycle_row: &chv_controlplane_store::NodeLifecycleRow,
    allow_workload_stop: bool,
    audit: Option<&AdoptedAudit<'_>>,
) -> Result<proto::AckResponse, ControlPlaneServiceError> {
    let now_ms = LifecycleServiceImplementation::now_ms();
    let target_node_id = {
        let trimmed = meta.target_node_id.trim();
        if trimmed.is_empty() || trimmed == node_id.as_str() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };
    let pool = lifecycle.rehome_pool();
    let repo = NodeRehomeRepository::new(pool.clone());
    let node_repo = lifecycle.rehome_node_repo();
    let already_draining = lifecycle_row.desired_state.eq_ignore_ascii_case("Draining");

    let workloads = node_repo.list_node_workloads(node_id).await?;
    let may_run: Vec<chv_controlplane_store::NodeWorkloadRow> = workloads
        .into_iter()
        .filter(LifecycleServiceImplementation::workload_may_run)
        .collect();

    let existing_plan = repo.find_unresolved_plan_for_node(node_id.as_str()).await?;
    let (plan, operation_id, fresh_generation) = if let Some(plan) = existing_plan {
        if plan.target_node_id != target_node_id || plan.allow_workload_stop != allow_workload_stop
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "node {} already has an unresolved re-home plan {} with a different immutable \
                 drain context (target {:?}, allow_workload_stop {})",
                node_id, plan.plan_id, plan.target_node_id, plan.allow_workload_stop
            )));
        }
        let Some(op_id) = plan.operation_id.as_deref() else {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "node {} unresolved re-home plan {} has no linked drain operation; refusing \
                 to synthesize an operation identity",
                node_id, plan.plan_id
            )));
        };
        let operation_id = OperationId::new(op_id.to_string()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid plan operation_id: {e}"))
        })?;
        let linked: Option<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT operation_type, resource_kind, resource_id, correlation_id \
             FROM operations WHERE operation_id = ?",
        )
        .bind(op_id)
        .fetch_optional(&pool)
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read re-home drain operation linkage: {e}"
            ))
        })?;
        let Some((operation_type, resource_kind, resource_id, correlation_id)) = linked else {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "node {} unresolved re-home plan {} references missing drain operation {}",
                node_id, plan.plan_id, op_id
            )));
        };
        if operation_type != "DrainNode"
            || resource_kind != "node"
            || resource_id.as_deref() != Some(node_id.as_str())
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "node {} unresolved re-home plan {} operation {} is not a DrainNode operation \
                 for this node",
                node_id, plan.plan_id, op_id
            )));
        }
        let caller_operation_id = meta.operation_id.trim();
        if !caller_operation_id.is_empty() && correlation_id.as_deref() != Some(caller_operation_id)
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "node {} unresolved re-home plan {} is linked to a different drain request \
                 operation",
                node_id, plan.plan_id
            )));
        }
        (plan, operation_id, None)
    } else {
        let resource_id = LifecycleServiceImplementation::resource_id_from_node_id(node_id)?;
        let (operation_id, generation, _created) = lifecycle
            .create_operation_and_emit_node_control(
                "DrainNode",
                node_id.clone(),
                ResourceKind::Node,
                Some(resource_id),
                meta,
                Some(format!(
                    "node-rehome:target={}:allow_workload_stop={}",
                    target_node_id.as_deref().unwrap_or(""),
                    allow_workload_stop
                )),
            )
            .await?;
        let plan_id = deterministic_plan_id(
            node_id.as_str(),
            operation_id.as_str(),
            target_node_id.as_deref(),
            allow_workload_stop,
            generation.get(),
        );
        let plan_audit = rehome_audit(
            "node_rehome.plan_requested",
            &plan_id,
            Some(operation_id.as_str()),
            Some(serde_json::json!({
                "node_id": node_id.as_str(),
                "plan_id": plan_id,
                "operation_id": operation_id.as_str(),
                "target_node_id": target_node_id,
                "allow_workload_stop": allow_workload_stop,
                "generation": generation.get(),
            })),
            AUDIT_OUTCOME_SUCCESS,
        );
        let outcome = match repo
            .create_or_reuse_plan(
                &CreateNodeRehomePlanInput {
                    plan_id: plan_id.clone(),
                    node_id: node_id.as_str().to_string(),
                    target_node_id: target_node_id.clone(),
                    allow_workload_stop,
                    requested_by: LifecycleServiceImplementation::normalize_requested_by(meta),
                    reason: meta
                        .target_node_id
                        .trim()
                        .is_empty()
                        .then(|| "operator drain".to_string()),
                    operation_id: Some(operation_id.as_str().to_string()),
                },
                Some(&plan_audit),
            )
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                let message = error.to_string();
                let fail_result = lifecycle
                    .fail_rehome_node_control_operation(&operation_id, "DRAIN_BLOCKED", &message)
                    .await;
                match fail_result {
                    Ok(()) => return Err(error.into()),
                    Err(node_error) => return Err(node_error),
                }
            }
        };
        if outcome.plan.state_enum()?.is_terminal() {
            if outcome.reused {
                let status: Option<String> =
                    sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                        .bind(operation_id.as_str())
                        .fetch_optional(&pool)
                        .await
                        .map_err(|e| {
                            ControlPlaneServiceError::Internal(format!(
                                "failed to read terminal re-home drain operation status: {e}"
                            ))
                        })?;
                if status.as_deref() == Some("Succeeded") {
                    return Ok(LifecycleServiceImplementation::ok_ack(
                        &operation_id,
                        "drain node already completed",
                    ));
                }
            }
            return Err(ControlPlaneServiceError::Conflict(format!(
                "node {} already has terminal re-home plan {} for this drain request context",
                node_id, outcome.plan.plan_id
            )));
        }
        (outcome.plan, operation_id, Some(generation))
    };

    // Set drain intent/Draining immediately; preserve node tuning because
    // set_drain_intent only patches drain fields. Persist the intent/audit but
    // do not terminalize the new operation until per-VM processing succeeds.
    if let Some(desired_generation) = fresh_generation {
        let local_audit_row = rehome_audit(
            "node_rehome.drain_started",
            &plan.plan_id,
            Some(operation_id.as_str()),
            Some(serde_json::json!({
                "node_id": node_id.as_str(),
                "plan_id": plan.plan_id,
                "operation_id": operation_id.as_str(),
                "target_node_id": plan.target_node_id,
                "allow_workload_stop": allow_workload_stop,
                "generation": desired_generation.get(),
            })),
            AUDIT_OUTCOME_SUCCESS,
        );
        let local_committed = AtomicBool::new(false);
        let local_adopted = AdoptedAudit::new(&local_audit_row, &local_committed);
        let effective_audit = match audit {
            Some(audit) => audit,
            None => &local_adopted,
        };
        let audit_insert = effective_audit.insert();
        lifecycle
            .persist_node_control_intent_adopted(&operation_id, Some(effective_audit), || async {
                node_repo
                    .set_drain_intent(
                        &NodeDrainIntentInput {
                            node_id: node_id.clone(),
                            desired_generation,
                            allow_workload_stop: Some(allow_workload_stop),
                            requested_by: LifecycleServiceImplementation::normalize_requested_by(
                                meta,
                            ),
                            updated_by: None,
                            requested_unix_ms: now_ms,
                        },
                        Some(audit_insert),
                    )
                    .await
            })
            .await?;
    } else if !already_draining {
        let existing_gen: Option<i64> = sqlx::query_scalar(
            "SELECT desired_generation FROM node_desired_state WHERE node_id = ?",
        )
        .bind(node_id.as_str())
        .fetch_optional(&pool)
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read node desired generation for re-home drain: {e}"
            ))
        })?;
        let next_gen = Generation::new(existing_gen.unwrap_or(0).saturating_add(1).max(1) as u64);
        let drain_audit_row = rehome_audit(
            "node_rehome.drain_started",
            &plan.plan_id,
            Some(operation_id.as_str()),
            Some(serde_json::json!({
                "node_id": node_id.as_str(),
                "plan_id": plan.plan_id,
                "operation_id": operation_id.as_str(),
                "allow_workload_stop": allow_workload_stop,
                "generation": next_gen.get(),
            })),
            AUDIT_OUTCOME_SUCCESS,
        );
        let local_committed = AtomicBool::new(false);
        let local_adopted = AdoptedAudit::new(&drain_audit_row, &local_committed);
        let effective_audit = match audit {
            Some(audit) => audit,
            None => &local_adopted,
        };
        let audit_insert = effective_audit.insert();
        lifecycle
            .persist_node_control_intent_adopted(&operation_id, Some(effective_audit), || async {
                node_repo
                    .set_drain_intent(
                        &NodeDrainIntentInput {
                            node_id: node_id.clone(),
                            desired_generation: next_gen,
                            allow_workload_stop: Some(allow_workload_stop),
                            requested_by: LifecycleServiceImplementation::normalize_requested_by(
                                meta,
                            ),
                            updated_by: None,
                            requested_unix_ms: now_ms,
                        },
                        Some(audit_insert),
                    )
                    .await
            })
            .await?;
    }

    let mut refusals: Vec<String> = Vec::new();
    for workload in &may_run {
        let vm_id = workload.vm_id.clone();
        let entry = match repo.get_entry(&plan.plan_id, &vm_id).await? {
            Some(existing) => existing,
            None => {
                let add_audit = rehome_audit(
                    "node_rehome.entry_added",
                    &plan.plan_id,
                    Some(operation_id.as_str()),
                    Some(serde_json::json!({
                        "node_id": node_id.as_str(),
                        "plan_id": plan.plan_id,
                        "operation_id": operation_id.as_str(),
                        "vm_id": vm_id,
                        "target_node_id": plan.target_node_id,
                        "generation": 1,
                    })),
                    AUDIT_OUTCOME_SUCCESS,
                );
                repo.add_entry(
                    &AddNodeRehomePlanEntryInput {
                        plan_id: plan.plan_id.clone(),
                        vm_id: vm_id.clone(),
                        requested_by: LifecycleServiceImplementation::normalize_requested_by(meta),
                    },
                    Some(&add_audit),
                )
                .await?
                .entry
            }
        };

        let state = entry.state_enum()?;
        let has_active_migration: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM migrations WHERE vm_id = ? \
             AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention') LIMIT 1",
        )
        .bind(&vm_id)
        .fetch_optional(&pool)
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to check active migrations for re-home VM {vm_id}: {e}"
            ))
        })?;
        match state {
            NodeRehomeEntryState::Migrating
            | NodeRehomeEntryState::NeedsAttention
            | NodeRehomeEntryState::Completed
            | NodeRehomeEntryState::Preflighting => {
                // Never stop an implicit migration target or post-send
                // ambiguous VM.
                continue;
            }
            NodeRehomeEntryState::Pending => {
                let decision = crate::node_rehome_preflight::evaluate_rehome_preflight(
                    &pool,
                    lifecycle.rehome_migration_network_cidr(),
                    lifecycle.rehome_migration_tls_policy(),
                    &crate::node_rehome_preflight::RehomePreflightInput {
                        vm_id: vm_id.clone(),
                        source_node_id: node_id.as_str().to_string(),
                        explicit_target_node_id: plan.target_node_id.clone(),
                        now_ms,
                    },
                )
                .await;
                let refusal = match decision {
                    Ok(decision) if decision.eligible => None,
                    Ok(decision) => Some((
                        decision
                            .refusal_code
                            .unwrap_or_else(|| "MIGRATION_PRECONDITION_FAILED".to_string()),
                        decision.refusal_message.unwrap_or_else(|| {
                            "strict re-home preflight refused this VM".to_string()
                        }),
                    )),
                    Err(error) => Some(match error {
                        chv_errors::ChvError::Precondition { code, reason } => (code, reason),
                        other => (
                            "MIGRATION_PRECONDITION_FAILED".to_string(),
                            other.to_string(),
                        ),
                    }),
                };
                if let Some((code, reason)) = refusal {
                    let blocked =
                        self_start_and_block_entry(&repo, &plan, &entry, &code, &reason).await?;
                    if !matches!(blocked.state.as_str(), "Blocked" | "Pending") {
                        // The entry raced into Preflighting/Migrating/Completed/
                        // NeedsAttention (or another terminal state); do not
                        // report a refusal/stop for state this drain no longer
                        // owns. A Pending entry that could not be started (for
                        // example because another entry is in flight) still
                        // counts as a refusal so a no-stop drain never falsely
                        // reports success.
                        continue;
                    }
                    refusals.push(format!("{vm_id}: {code}: {reason}"));
                    if allow_workload_stop && has_active_migration.is_none() {
                        if let Err(error) = lifecycle
                            .journal_workload_stop(
                                node_id,
                                &vm_id,
                                false,
                                meta,
                                Some(&operation_id),
                            )
                            .await
                        {
                            let message =
                                format!("failed to journal StopVm for drain of {vm_id}: {error}");
                            lifecycle
                                .fail_all_retryable_node_control_operations(
                                    "DrainNode",
                                    node_id,
                                    "DRAIN_BLOCKED",
                                    &message,
                                )
                                .await?;
                            return Err(LifecycleServiceImplementation::cluster_refusal(
                                409,
                                "DRAIN_BLOCKED",
                                message,
                            ));
                        }
                    }
                    tracing::info!(
                        node_id = %node_id,
                        plan_id = %plan.plan_id,
                        operation_id = %operation_id,
                        vm_id = %vm_id,
                        destination = ?plan.target_node_id,
                        refusal_code = %code,
                        generation = blocked.generation,
                        entry_state = %blocked.state,
                        "node re-home drain left refused VM running"
                    );
                }
            }
            NodeRehomeEntryState::Blocked => {
                let code = entry
                    .refusal_code
                    .clone()
                    .unwrap_or_else(|| "MIGRATION_PRECONDITION_FAILED".to_string());
                let reason = entry
                    .refusal_reason
                    .clone()
                    .unwrap_or_else(|| "VM is blocked in the re-home plan".to_string());
                refusals.push(format!("{vm_id}: {code}: {reason}"));
                if allow_workload_stop && has_active_migration.is_none() {
                    if let Err(error) = lifecycle
                        .journal_workload_stop(node_id, &vm_id, false, meta, Some(&operation_id))
                        .await
                    {
                        let message =
                            format!("failed to journal StopVm for drain of {vm_id}: {error}");
                        lifecycle
                            .fail_all_retryable_node_control_operations(
                                "DrainNode",
                                node_id,
                                "DRAIN_BLOCKED",
                                &message,
                            )
                            .await?;
                        return Err(LifecycleServiceImplementation::cluster_refusal(
                            409,
                            "DRAIN_BLOCKED",
                            message,
                        ));
                    }
                }
            }
            NodeRehomeEntryState::Failed
            | NodeRehomeEntryState::RolledBack
            | NodeRehomeEntryState::Cancelled => {
                // Migration outcomes are never silently converted into a
                // workload stop.
                continue;
            }
        }
    }

    if !refusals.is_empty() && !allow_workload_stop {
        let message = format!(
            "node {} re-home drain is blocked by {} workload(s): {}",
            node_id,
            refusals.len(),
            refusals.join("; ")
        );
        lifecycle
            .fail_all_retryable_node_control_operations(
                "DrainNode",
                node_id,
                "DRAIN_BLOCKED",
                &message,
            )
            .await?;
        metrics::histogram!(
            "chv_cluster_drain_duration_seconds",
            "result" => "blocked"
        )
        .record(elapsed_plan_seconds(&plan));
        tracing::warn!(
            node_id = %node_id,
            plan_id = %plan.plan_id,
            operation_id = %operation_id,
            refusal_code = "DRAIN_BLOCKED",
            generation = plan.generation,
            "core-managed drain blocked with truthful per-VM refusals"
        );
        return Err(LifecycleServiceImplementation::cluster_refusal(
            409,
            "DRAIN_BLOCKED",
            message,
        ));
    }

    lifecycle
        .complete_rehome_node_control_operation("DrainNode", node_id, &operation_id)
        .await?;
    tracing::info!(
        node_id = %node_id,
        plan_id = %plan.plan_id,
        operation_id = %operation_id,
        allow_workload_stop,
        generation = plan.generation,
        "core-managed drain accepted"
    );

    // Complete a no-workload/empty plan only with fresh node-empty proof.
    let service = NodeRehomeService::new(lifecycle.clone());
    let _ = service.observe_outcomes(now_ms).await?;

    let summary = if already_draining {
        "drain node already requested"
    } else {
        "drain node accepted"
    };
    Ok(LifecycleServiceImplementation::ok_ack(
        &operation_id,
        summary,
    ))
}

async fn self_start_and_block_entry(
    repo: &NodeRehomeRepository,
    plan: &NodeRehomePlanRow,
    entry: &NodeRehomePlanEntryRow,
    code: &str,
    reason: &str,
) -> Result<NodeRehomePlanEntryRow, ControlPlaneServiceError> {
    if plan.state != "Active" {
        return Ok(entry.clone());
    }
    let preflighting = match repo
        .start_entry_preflight(
            &StartNodeRehomeEntryPreflightInput {
                plan_id: plan.plan_id.clone(),
                vm_id: entry.vm_id.clone(),
                expected_generation: entry.generation,
                actor: Some("drain".to_string()),
            },
            Some(&rehome_audit(
                "node_rehome.preflight_started",
                &plan.plan_id,
                plan.operation_id.as_deref(),
                Some(serde_json::json!({
                    "node_id": plan.node_id,
                    "plan_id": plan.plan_id,
                    "vm_id": entry.vm_id,
                    "generation": entry.generation,
                })),
                AUDIT_OUTCOME_SUCCESS,
            )),
        )
        .await
    {
        Ok(row) => row,
        Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => {
            return repo
                .get_entry(&plan.plan_id, &entry.vm_id)
                .await?
                .ok_or_else(|| {
                    ControlPlaneServiceError::Internal(format!(
                        "re-home entry {} disappeared while blocking",
                        entry.vm_id
                    ))
                });
        }
        Err(error) => return Err(error.into()),
    };
    let audit_row = rehome_audit(
        "node_rehome.preflight_blocked",
        &plan.plan_id,
        plan.operation_id.as_deref(),
        Some(serde_json::json!({
            "node_id": plan.node_id,
            "plan_id": plan.plan_id,
            "operation_id": plan.operation_id,
            "vm_id": entry.vm_id,
            "refusal_code": code,
            "generation": preflighting.generation,
        })),
        AUDIT_OUTCOME_FAILED,
    );
    match repo
        .block_entry(
            &BlockNodeRehomeEntryInput {
                plan_id: plan.plan_id.clone(),
                vm_id: entry.vm_id.clone(),
                expected_generation: preflighting.generation,
                refusal_code: code.to_string(),
                refusal_reason: reason.to_string(),
                actor: Some("drain".to_string()),
            },
            Some(&audit_row),
        )
        .await
    {
        Ok(row) => Ok(row),
        Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => repo
            .get_entry(&plan.plan_id, &entry.vm_id)
            .await?
            .ok_or_else(|| {
                ControlPlaneServiceError::Internal(format!(
                    "re-home entry {} disappeared while blocking",
                    entry.vm_id
                ))
            }),
        Err(error) => Err(error.into()),
    }
}

const REHOME_AUDIT_METADATA_KEYS: &[&str] = &[
    "allow_workload_stop",
    "desired_state",
    "destination_node_id",
    "entry_state",
    "force",
    "generation",
    "may_run_workloads",
    "migration_id",
    "migration_phase",
    "node_id",
    "observed_at_ms",
    "operation_id",
    "placement_generation",
    "plan_id",
    "reason",
    "refusal_code",
    "result",
    "state",
    "target_node_id",
    "vm_id",
];

const REHOME_AUDIT_METADATA_MAX_BYTES: usize = 16 * 1024;
const REHOME_AUDIT_STRING_LIMITS: &[usize] = &[1024, 256, 64, 16];

/// Redact re-home audit metadata to the allowlisted scalar keys and bound its
/// size. The maintenance force `reason` is allowlisted and only truncated when
/// needed to keep the row within the audit metadata budget.
fn sanitize_rehome_audit_metadata(value: serde_json::Value, max_string_chars: usize) -> String {
    let serde_json::Value::Object(map) = value else {
        return "{}".to_string();
    };
    let mut sanitized = serde_json::Map::new();
    for (key, value) in map {
        if !REHOME_AUDIT_METADATA_KEYS.contains(&key.as_str()) {
            continue;
        }
        let scalar = match value {
            serde_json::Value::String(text) => {
                serde_json::Value::String(text.chars().take(max_string_chars).collect::<String>())
            }
            serde_json::Value::Number(number) => serde_json::Value::Number(number),
            serde_json::Value::Bool(flag) => serde_json::Value::Bool(flag),
            serde_json::Value::Null => serde_json::Value::Null,
            _ => continue,
        };
        sanitized.insert(key, scalar);
    }
    serde_json::Value::Object(sanitized).to_string()
}

pub(crate) fn rehome_audit(
    action: &str,
    resource_id: &str,
    operation_id: Option<&str>,
    metadata: Option<serde_json::Value>,
    outcome: &str,
) -> AuditOutboxInsert {
    let now = chv_common::now_unix_ms();
    let metadata = metadata
        .map(|value| {
            for limit in REHOME_AUDIT_STRING_LIMITS {
                let rendered = sanitize_rehome_audit_metadata(value.clone(), *limit);
                if rendered.len() <= REHOME_AUDIT_METADATA_MAX_BYTES {
                    return rendered;
                }
            }
            "{}".to_string()
        })
        .unwrap_or_else(|| "{}".to_string());
    let truncated_resource: String = resource_id
        .chars()
        .take(REHOME_AUDIT_OBJECT_LIMIT)
        .collect();
    AuditOutboxInsert {
        outbox_id: chv_common::gen_resource_id(),
        audit_id: chv_common::gen_resource_id(),
        created_at_ms: now,
        payload: AuditLogInsert {
            occurred_at_ms: now,
            actor_id: AUDIT_ANONYMOUS_ACTOR_ID.to_string(),
            actor_username: AUDIT_ANONYMOUS_USERNAME.to_string(),
            actor_role: AUDIT_ANONYMOUS_ROLE.to_string(),
            action: action.to_string(),
            method: "gRPC".to_string(),
            path: format!("{REHOME_SERVICE_PATH}/{action}"),
            resource_kind: Some("node_rehome_plan".to_string()),
            resource_id: Some(truncated_resource),
            outcome: outcome.to_string(),
            status_code: if outcome == AUDIT_OUTCOME_SUCCESS {
                200
            } else {
                409
            },
            correlation_id: None,
            operation_id: operation_id.map(str::to_string),
            source_ip: None,
            metadata,
        },
    }
}

fn deterministic_plan_id(
    node_id: &str,
    operation_id: &str,
    target_node_id: Option<&str>,
    allow_workload_stop: bool,
    generation: u64,
) -> String {
    let digest = chv_common::sha256_hex(&format!(
        "{node_id}\n{operation_id}\n{}\n{allow_workload_stop}\n{generation}",
        target_node_id.unwrap_or("")
    ));
    format!("rehome-{}", &digest[..32])
}

fn admission_token(plan_id: &str, vm_id: &str, entry_generation: i64) -> String {
    format!("node-rehome:{plan_id}:{vm_id}:g{entry_generation}")
}

#[allow(
    clippy::expect_used,
    reason = "sha256 hex prefix is a non-empty safe operation id"
)]
pub(crate) fn deterministic_migration_operation_id(
    plan_id: &str,
    vm_id: &str,
    entry_generation: i64,
) -> OperationId {
    let digest = chv_common::sha256_hex(&admission_token(plan_id, vm_id, entry_generation));
    OperationId::new(format!("RehomeMigrate-{}", &digest[..32]))
        .expect("sha256 hex prefix is a non-empty safe operation id")
}

fn elapsed_plan_seconds(plan: &NodeRehomePlanRow) -> f64 {
    let Ok(parsed) = chv_common::datetime::parse_rfc3339(&plan.requested_at) else {
        return 0.0;
    };
    let requested_ms = chv_common::datetime::unix_timestamp_millis(parsed);
    let elapsed = chv_common::now_unix_ms().saturating_sub(requested_ms);
    (elapsed.max(0) as f64) / 1000.0
}
