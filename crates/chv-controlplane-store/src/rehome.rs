//! Repository for the P7-6 durable node re-home plan/entry tables (#871/#1050).
//!
//! A re-home plan is the durable, level-triggered carrier for an explicit
//! operator `DrainNode` request on a core-managed node (design addendum §6.2).
//! It is not a migration engine and never changes node membership/desired
//! state: service lanes evaluate preflight and drive the approved P7-5 Core
//! migration path; this store owns plan/entry state, CAS fences, the
//! one-in-flight guard, refusal/audit truth, idempotent plan creation, and
//! deterministic final-state recording derived from linked Core migration
//! rows/proofs.
//!
//! Invariants enforced here:
//! - at most one unresolved plan (`Active`/`Blocked`/`NeedsAttention`) per
//!   node, with immutable identity/normalized request context;
//! - idempotent replay of the same normalized drain request reuses the plan
//!   without overwriting, cancelling, or resetting progress; conflicting
//!   active requests refuse;
//! - at most one in-flight entry (`Preflighting`/`Migrating`) per plan,
//!   enforced by `BEGIN IMMEDIATE` checks plus a partial unique index;
//! - scheduling/claiming is refused unless the plan is `Active`; entering
//!   `NeedsAttention` atomically parks the plan so no further VM is scheduled
//!   until an explicit operator `resolve`/`resume`/`cancel`;
//! - entry final outcomes are validated against the linked P7-5 Core migration
//!   row and durable proof markers; `NeedsAttention` requires post-send/
//!   receiver-ready/NeedsAttention/cleanup evidence, rollback requires pre-send
//!   evidence, and completion requires a `Completed` Core row with all proof
//!   markers;
//! - plan `Completed` requires a fresh server-recorded node-empty proof and no
//!   entry outside `Completed`/`Cancelled`; the node remains `Draining`
//!   (service/node state is never mutated here).

use crate::audit_outbox::{enqueue_adopted_row, AuditOutboxInsert};
use crate::{StoreError, StorePool};
use sqlx::SqliteConnection;
use std::fmt;
use std::str::FromStr;

/// Maximum age of a node-empty proof accepted by [`NodeRehomeRepository::complete_plan`].
pub const NODE_REHOME_PROOF_MAX_AGE_MS: i64 = 60_000;
/// Tolerated clock skew for a future-dated node-empty proof.
pub const NODE_REHOME_PROOF_FUTURE_SKEW_MS: i64 = 5_000;

const PLAN_COLUMNS: &str = r#"
    plan_id, node_id, target_node_id, state, allow_workload_stop,
    requested_by, requested_at, reason, operation_id,
    refusal_code, refusal_reason, error_message, generation,
    node_empty_proof_observed_at_ms, node_empty_proof_recorded_at,
    node_empty_proof_fresh_until_ms, node_empty_proof_evidence_json,
    cancel_requested_at, cancel_requested_by, cancel_reason,
    cancelled_at, cancelled_by, resolved_at, resolved_by,
    resolution_reason, resumed_at, resumed_by, resume_reason,
    updated_by, created_at, updated_at, completed_at
"#;

const ENTRY_COLUMNS: &str = r#"
    plan_id, vm_id, state, destination_node_id, migration_id,
    operation_id, placement_generation, source_expected_vm_version,
    destination_expected_vm_version, handoff_epoch, preflight_report_json,
    refusal_code, refusal_reason, error_message, requested_by, updated_by,
    resolved_at, resolved_by, resolution_reason, cancelled_at, cancelled_by,
    cancel_reason, started_at, completed_at, created_at, updated_at, generation
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeRehomePlanState {
    Active,
    Blocked,
    NeedsAttention,
    Completed,
    Cancelled,
}

impl NodeRehomePlanState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Blocked => "Blocked",
            Self::NeedsAttention => "NeedsAttention",
            Self::Completed => "Completed",
            Self::Cancelled => "Cancelled",
        }
    }

    pub const fn is_unresolved(self) -> bool {
        matches!(self, Self::Active | Self::Blocked | Self::NeedsAttention)
    }

    pub const fn is_terminal(self) -> bool {
        !self.is_unresolved()
    }
}

impl fmt::Display for NodeRehomePlanState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for NodeRehomePlanState {
    type Err = StoreError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "Active" => Ok(Self::Active),
            "Blocked" => Ok(Self::Blocked),
            "NeedsAttention" => Ok(Self::NeedsAttention),
            "Completed" => Ok(Self::Completed),
            "Cancelled" => Ok(Self::Cancelled),
            other => Err(StoreError::InvalidConfiguration {
                reason: format!("unknown node re-home plan state {other:?}"),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeRehomeEntryState {
    Pending,
    Preflighting,
    Migrating,
    Completed,
    Blocked,
    Failed,
    RolledBack,
    NeedsAttention,
    Cancelled,
}

impl NodeRehomeEntryState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Preflighting => "Preflighting",
            Self::Migrating => "Migrating",
            Self::Completed => "Completed",
            Self::Blocked => "Blocked",
            Self::Failed => "Failed",
            Self::RolledBack => "RolledBack",
            Self::NeedsAttention => "NeedsAttention",
            Self::Cancelled => "Cancelled",
        }
    }

    pub const fn is_in_flight(self) -> bool {
        matches!(self, Self::Preflighting | Self::Migrating)
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed
                | Self::Blocked
                | Self::Failed
                | Self::RolledBack
                | Self::NeedsAttention
                | Self::Cancelled
        )
    }
}

impl fmt::Display for NodeRehomeEntryState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for NodeRehomeEntryState {
    type Err = StoreError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "Pending" => Ok(Self::Pending),
            "Preflighting" => Ok(Self::Preflighting),
            "Migrating" => Ok(Self::Migrating),
            "Completed" => Ok(Self::Completed),
            "Blocked" => Ok(Self::Blocked),
            "Failed" => Ok(Self::Failed),
            "RolledBack" => Ok(Self::RolledBack),
            "NeedsAttention" => Ok(Self::NeedsAttention),
            "Cancelled" => Ok(Self::Cancelled),
            other => Err(StoreError::InvalidConfiguration {
                reason: format!("unknown node re-home entry state {other:?}"),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct NodeRehomePlanRow {
    pub plan_id: String,
    pub node_id: String,
    pub target_node_id: Option<String>,
    pub state: String,
    pub allow_workload_stop: bool,
    pub requested_by: Option<String>,
    pub requested_at: String,
    pub reason: Option<String>,
    pub operation_id: Option<String>,
    pub refusal_code: Option<String>,
    pub refusal_reason: Option<String>,
    pub error_message: Option<String>,
    pub generation: i64,
    pub node_empty_proof_observed_at_ms: Option<i64>,
    pub node_empty_proof_recorded_at: Option<String>,
    pub node_empty_proof_fresh_until_ms: Option<i64>,
    pub node_empty_proof_evidence_json: Option<String>,
    pub cancel_requested_at: Option<String>,
    pub cancel_requested_by: Option<String>,
    pub cancel_reason: Option<String>,
    pub cancelled_at: Option<String>,
    pub cancelled_by: Option<String>,
    pub resolved_at: Option<String>,
    pub resolved_by: Option<String>,
    pub resolution_reason: Option<String>,
    pub resumed_at: Option<String>,
    pub resumed_by: Option<String>,
    pub resume_reason: Option<String>,
    pub updated_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
}

impl NodeRehomePlanRow {
    pub fn state_enum(&self) -> Result<NodeRehomePlanState, StoreError> {
        self.state.parse()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct NodeRehomePlanEntryRow {
    pub plan_id: String,
    pub vm_id: String,
    pub state: String,
    pub destination_node_id: Option<String>,
    pub migration_id: Option<String>,
    pub operation_id: Option<String>,
    pub placement_generation: Option<i64>,
    pub source_expected_vm_version: Option<i64>,
    pub destination_expected_vm_version: Option<i64>,
    pub handoff_epoch: Option<i64>,
    pub preflight_report_json: Option<String>,
    pub refusal_code: Option<String>,
    pub refusal_reason: Option<String>,
    pub error_message: Option<String>,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub resolved_at: Option<String>,
    pub resolved_by: Option<String>,
    pub resolution_reason: Option<String>,
    pub cancelled_at: Option<String>,
    pub cancelled_by: Option<String>,
    pub cancel_reason: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub generation: i64,
}

impl NodeRehomePlanEntryRow {
    pub fn state_enum(&self) -> Result<NodeRehomeEntryState, StoreError> {
        self.state.parse()
    }
}

#[derive(Debug, Clone)]
pub struct CreateNodeRehomePlanInput {
    pub plan_id: String,
    pub node_id: String,
    pub target_node_id: Option<String>,
    pub allow_workload_stop: bool,
    pub requested_by: Option<String>,
    pub reason: Option<String>,
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRehomePlanCreateOutcome {
    pub plan: NodeRehomePlanRow,
    /// `true` when an existing identical plan was returned without mutation.
    pub reused: bool,
}

#[derive(Debug, Clone)]
pub struct AddNodeRehomePlanEntryInput {
    pub plan_id: String,
    pub vm_id: String,
    pub requested_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRehomeEntryCreateOutcome {
    pub entry: NodeRehomePlanEntryRow,
    /// `true` when the `(plan_id, vm_id)` entry already existed.
    pub reused: bool,
}

#[derive(Debug, Clone)]
pub struct MarkNodeRehomePlanBlockedInput {
    pub plan_id: String,
    pub expected_state: NodeRehomePlanState,
    pub expected_generation: i64,
    pub refusal_code: String,
    pub refusal_reason: String,
    pub actor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MarkNodeRehomePlanNeedsAttentionInput {
    pub plan_id: String,
    pub expected_state: NodeRehomePlanState,
    pub expected_generation: i64,
    pub refusal_code: Option<String>,
    pub refusal_reason: String,
    pub actor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolveNodeRehomePlanInput {
    pub plan_id: String,
    pub expected_state: NodeRehomePlanState,
    pub expected_generation: i64,
    pub reason: String,
    pub actor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResumeNodeRehomePlanInput {
    pub plan_id: String,
    pub expected_state: NodeRehomePlanState,
    pub expected_generation: i64,
    pub reason: String,
    pub actor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CancelNodeRehomePlanInput {
    pub plan_id: String,
    pub expected_state: NodeRehomePlanState,
    pub expected_generation: i64,
    pub reason: String,
    pub actor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NodeEmptyProofInput {
    /// Server-observed instant when the node was proven to have no may-run VM.
    pub observed_at_ms: i64,
    /// Caller-built JSON evidence; must be non-empty valid JSON.
    pub evidence_json: String,
}

#[derive(Debug, Clone)]
pub struct CompleteNodeRehomePlanInput {
    pub plan_id: String,
    pub expected_state: NodeRehomePlanState,
    pub expected_generation: i64,
    pub proof: NodeEmptyProofInput,
    pub actor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StartNodeRehomeEntryPreflightInput {
    pub plan_id: String,
    pub vm_id: String,
    pub expected_generation: i64,
    pub actor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BlockNodeRehomeEntryInput {
    pub plan_id: String,
    pub vm_id: String,
    pub expected_generation: i64,
    pub refusal_code: String,
    pub refusal_reason: String,
    pub actor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BindNodeRehomeMigrationInput {
    pub plan_id: String,
    pub vm_id: String,
    pub expected_generation: i64,
    pub destination_node_id: String,
    pub migration_id: String,
    pub operation_id: String,
    pub placement_generation: i64,
    pub source_expected_vm_version: i64,
    pub destination_expected_vm_version: i64,
    pub handoff_epoch: i64,
    pub preflight_report_json: Option<String>,
    pub actor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MarkNodeRehomeEntryNeedsAttentionInput {
    pub plan_id: String,
    pub vm_id: String,
    pub expected_entry_generation: i64,
    pub expected_plan_generation: i64,
    pub refusal_code: Option<String>,
    pub refusal_reason: String,
    pub actor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CancelNodeRehomeEntryInput {
    pub plan_id: String,
    pub vm_id: String,
    pub expected_generation: i64,
    pub reason: String,
    pub actor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolveNodeRehomeEntryAttentionInput {
    pub plan_id: String,
    pub vm_id: String,
    pub expected_entry_generation: i64,
    pub expected_plan_generation: i64,
    pub reason: String,
    pub actor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ConvergeNodeRehomeEntryInput {
    pub plan_id: String,
    pub vm_id: String,
    pub expected_entry_generation: i64,
    pub expected_plan_generation: i64,
    pub actor: Option<String>,
}

/// One joined plan/entry projection for restart/reaper convergence scans.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct NodeRehomeConvergenceCandidate {
    pub plan_id: String,
    pub node_id: String,
    pub plan_state: String,
    pub plan_generation: i64,
    pub vm_id: String,
    pub entry_state: String,
    pub entry_generation: i64,
    pub migration_id: Option<String>,
    pub destination_node_id: Option<String>,
    pub entry_updated_at: String,
}

/// Bounded, read-only operator status summary for one node.
///
/// Counts are aggregate SQL facts across all persisted plans/entries for the
/// node (so summary counts stay total even when a caller only pages a bounded
/// plan list); `blocks_maintenance_entry` uses the same rule as
/// [`NodeRehomeNodeActivity::blocks_maintenance_entry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRehomeNodeSummary {
    pub node_id: String,
    pub unresolved_plan: Option<NodeRehomePlanRow>,
    pub blocked_entry_count: i64,
    pub needs_attention_entry_count: i64,
    pub in_flight_entry_count: i64,
    pub non_terminal_migration_count: i64,
}

impl NodeRehomeNodeSummary {
    pub fn blocks_maintenance_entry(&self) -> bool {
        self.unresolved_plan.is_some()
            || self.in_flight_entry_count > 0
            || self.needs_attention_entry_count > 0
            || self.non_terminal_migration_count > 0
    }
}

/// Stable cursor for bounded actionable convergence candidate pages
/// ordered by `(entry.updated_at, plan_id, vm_id)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRehomeConvergenceCursor {
    pub entry_updated_at: String,
    pub plan_id: String,
    pub vm_id: String,
}

/// Stable cursor for bounded unresolved plan pages ordered by
/// `(updated_at, plan_id)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRehomePlanListCursor {
    pub updated_at: String,
    pub plan_id: String,
}

/// Stable cursor for bounded per-plan entry pages ordered by
/// `(created_at, vm_id)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRehomePlanEntryCursor {
    pub created_at: String,
    pub vm_id: String,
}

/// Lifecycle/maintenance refusal projection for one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRehomeNodeActivity {
    pub node_id: String,
    pub unresolved_plan: Option<NodeRehomePlanRow>,
    pub in_flight_entries: Vec<NodeRehomePlanEntryRow>,
    pub needs_attention_entries: Vec<NodeRehomePlanEntryRow>,
    pub non_terminal_migration_ids: Vec<String>,
}

impl NodeRehomeNodeActivity {
    pub fn blocks_maintenance_entry(&self) -> bool {
        self.unresolved_plan.is_some()
            || !self.in_flight_entries.is_empty()
            || !self.needs_attention_entries.is_empty()
            || !self.non_terminal_migration_ids.is_empty()
    }
}

#[derive(Clone)]
pub struct NodeRehomeRepository {
    pool: StorePool,
}

impl NodeRehomeRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }
}

fn invalid(reason: impl Into<String>) -> StoreError {
    StoreError::InvalidConfiguration {
        reason: reason.into(),
    }
}

fn required_trimmed(field: &str, value: &str) -> Result<String, StoreError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(invalid(format!("{field} must not be empty")));
    }
    if trimmed.len() > 256 {
        return Err(invalid(format!("{field} must be at most 256 bytes")));
    }
    Ok(trimmed.to_string())
}

fn optional_trimmed(field: &str, value: Option<&str>) -> Result<Option<String>, StoreError> {
    match value {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.len() > 256 {
                return Err(invalid(format!("{field} must be at most 256 bytes")));
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

fn required_optional_field(field: &str, value: Option<&str>) -> Result<Option<String>, StoreError> {
    match value {
        None => Ok(None),
        Some(raw) => Ok(Some(required_trimmed(field, raw)?)),
    }
}

fn positive_i64(field: &str, value: i64) -> Result<i64, StoreError> {
    if value <= 0 {
        return Err(invalid(format!("{field} must be positive")));
    }
    Ok(value)
}

fn entry_id(plan_id: &str, vm_id: &str) -> String {
    format!("{plan_id}/{vm_id}")
}

async fn fetch_plan_on(
    conn: &mut SqliteConnection,
    plan_id: &str,
) -> Result<Option<NodeRehomePlanRow>, StoreError> {
    let sql = format!("SELECT {PLAN_COLUMNS} FROM node_rehome_plans WHERE plan_id = ?");
    let row = sqlx::query_as::<_, NodeRehomePlanRow>(sqlx::AssertSqlSafe(sql))
        .bind(plan_id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row)
}

async fn fetch_entry_on(
    conn: &mut SqliteConnection,
    plan_id: &str,
    vm_id: &str,
) -> Result<Option<NodeRehomePlanEntryRow>, StoreError> {
    let sql = format!(
        "SELECT {ENTRY_COLUMNS} FROM node_rehome_plan_entries WHERE plan_id = ? AND vm_id = ?"
    );
    let row = sqlx::query_as::<_, NodeRehomePlanEntryRow>(sqlx::AssertSqlSafe(sql))
        .bind(plan_id)
        .bind(vm_id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row)
}

async fn require_plan_on(
    conn: &mut SqliteConnection,
    plan_id: &str,
) -> Result<NodeRehomePlanRow, StoreError> {
    fetch_plan_on(conn, plan_id)
        .await?
        .ok_or_else(|| StoreError::NotFound {
            entity: "node_rehome_plan",
            id: plan_id.to_string(),
        })
}

async fn require_entry_on(
    conn: &mut SqliteConnection,
    plan_id: &str,
    vm_id: &str,
) -> Result<NodeRehomePlanEntryRow, StoreError> {
    fetch_entry_on(conn, plan_id, vm_id)
        .await?
        .ok_or_else(|| StoreError::NotFound {
            entity: "node_rehome_plan_entry",
            id: entry_id(plan_id, vm_id),
        })
}

fn ensure_plan_generation(
    plan: &NodeRehomePlanRow,
    expected_generation: i64,
) -> Result<(), StoreError> {
    if plan.generation != expected_generation {
        return Err(StoreError::StaleVersion {
            entity: "node_rehome_plan",
            id: plan.plan_id.clone(),
            current: plan.generation,
            expected: expected_generation,
        });
    }
    Ok(())
}

fn ensure_plan_state(
    plan: &NodeRehomePlanRow,
    expected_state: NodeRehomePlanState,
) -> Result<(), StoreError> {
    let current = plan.state_enum()?;
    if current != expected_state {
        return Err(StoreError::Conflict {
            entity: "node_rehome_plan",
            id: plan.plan_id.clone(),
            reason: format!("state CAS mismatch: expected {expected_state}, current {current}"),
        });
    }
    Ok(())
}

fn ensure_plan_cas(
    plan: &NodeRehomePlanRow,
    expected_state: NodeRehomePlanState,
    expected_generation: i64,
) -> Result<(), StoreError> {
    ensure_plan_generation(plan, expected_generation)?;
    ensure_plan_state(plan, expected_state)
}

fn ensure_entry_generation(
    entry: &NodeRehomePlanEntryRow,
    expected_generation: i64,
) -> Result<(), StoreError> {
    if entry.generation != expected_generation {
        return Err(StoreError::StaleVersion {
            entity: "node_rehome_plan_entry",
            id: entry_id(&entry.plan_id, &entry.vm_id),
            current: entry.generation,
            expected: expected_generation,
        });
    }
    Ok(())
}

fn plan_requires_attention(plan: &NodeRehomePlanRow) -> Result<(), StoreError> {
    match plan.state_enum()? {
        NodeRehomePlanState::Active => Ok(()),
        NodeRehomePlanState::Blocked => Err(StoreError::Conflict {
            entity: "node_rehome_plan",
            id: plan.plan_id.clone(),
            reason: "plan is Blocked; explicit operator resume is required".to_string(),
        }),
        NodeRehomePlanState::NeedsAttention => Err(StoreError::Conflict {
            entity: "node_rehome_plan",
            id: plan.plan_id.clone(),
            reason: "plan has NeedsAttention; explicit operator resolution is required before scheduling"
                .to_string(),
        }),
        NodeRehomePlanState::Completed | NodeRehomePlanState::Cancelled => {
            Err(StoreError::Conflict {
                entity: "node_rehome_plan",
                id: plan.plan_id.clone(),
                reason: format!("plan is terminal ({})", plan.state),
            })
        }
    }
}

async fn ensure_vm_on_node_on(
    conn: &mut SqliteConnection,
    vm_id: &str,
    node_id: &str,
) -> Result<(), StoreError> {
    let exists: Option<i64> = sqlx::query_scalar(
        r#"
        SELECT 1
        FROM live_vms v
        LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        LEFT JOIN vm_observed_state vos ON vos.vm_id = v.vm_id
        WHERE v.vm_id = ?
          AND (vds.target_node_id = ? OR vos.node_id = ? OR v.node_id = ?)
        LIMIT 1
        "#,
    )
    .bind(vm_id)
    .bind(node_id)
    .bind(node_id)
    .bind(node_id)
    .fetch_optional(&mut *conn)
    .await?;
    if exists.is_none() {
        return Err(StoreError::Conflict {
            entity: "vm",
            id: vm_id.to_string(),
            reason: format!("VM is not associated with node {node_id} or is not live"),
        });
    }
    Ok(())
}

impl NodeRehomeRepository {
    /// Create or idempotently reuse the durable plan for an explicit drain
    /// request. The normalized request context is
    /// `(node_id, target_node_id, allow_workload_stop, operation_id)`.
    pub async fn create_or_reuse_plan(
        &self,
        input: &CreateNodeRehomePlanInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomePlanCreateOutcome, StoreError> {
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let node_id = required_trimmed("node_id", &input.node_id)?;
        let target_node_id =
            required_optional_field("target_node_id", input.target_node_id.as_deref())?;
        if target_node_id.as_deref() == Some(node_id.as_str()) {
            return Err(invalid("target_node_id must differ from node_id"));
        }
        let operation_id = required_optional_field("operation_id", input.operation_id.as_deref())?;
        let requested_by = optional_trimmed("requested_by", input.requested_by.as_deref())?;
        let reason = optional_trimmed("reason", input.reason.as_deref())?;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        if let Some(existing) = fetch_plan_on(&mut tx, &plan_id).await? {
            let same_context = existing.node_id == node_id
                && existing.target_node_id == target_node_id
                && existing.allow_workload_stop == input.allow_workload_stop
                && existing.operation_id == operation_id;
            if !same_context {
                return Err(StoreError::Conflict {
                    entity: "node_rehome_plan",
                    id: plan_id,
                    reason: "existing plan has different normalized drain request context"
                        .to_string(),
                });
            }
            return Ok(NodeRehomePlanCreateOutcome {
                plan: existing,
                reused: true,
            });
        }

        let node_row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT removed_at FROM nodes WHERE node_id = ?")
                .bind(&node_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((removed_at,)) = node_row else {
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id,
            });
        };
        if removed_at.is_some() {
            return Err(StoreError::Conflict {
                entity: "node",
                id: node_id,
                reason: "node is removed".to_string(),
            });
        }
        if let Some(target) = target_node_id.as_deref() {
            let target_row: Option<(Option<String>,)> =
                sqlx::query_as("SELECT removed_at FROM nodes WHERE node_id = ?")
                    .bind(target)
                    .fetch_optional(&mut *tx)
                    .await?;
            let Some((target_removed,)) = target_row else {
                return Err(StoreError::NotFound {
                    entity: "target_node",
                    id: target.to_string(),
                });
            };
            if target_removed.is_some() {
                return Err(StoreError::Conflict {
                    entity: "target_node",
                    id: target.to_string(),
                    reason: "target node is removed".to_string(),
                });
            }
        }

        let unresolved_sql = format!(
            "SELECT {PLAN_COLUMNS} FROM node_rehome_plans \
             WHERE node_id = ? AND state IN ('Active', 'Blocked', 'NeedsAttention')"
        );
        let unresolved =
            sqlx::query_as::<_, NodeRehomePlanRow>(sqlx::AssertSqlSafe(unresolved_sql))
                .bind(&node_id)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some(existing) = unresolved {
            let same_context = existing.target_node_id == target_node_id
                && existing.allow_workload_stop == input.allow_workload_stop
                && existing.operation_id == operation_id
                && operation_id.is_some();
            if same_context {
                return Ok(NodeRehomePlanCreateOutcome {
                    plan: existing,
                    reused: true,
                });
            }
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan",
                id: existing.plan_id,
                reason: format!(
                    "node {node_id} already has an unresolved re-home plan; cancel or resolve it explicitly before creating another"
                ),
            });
        }

        sqlx::query(
            r#"
            INSERT INTO node_rehome_plans (
                plan_id, node_id, target_node_id, state, allow_workload_stop,
                requested_by, requested_at, reason, operation_id,
                updated_by, created_at, updated_at, generation
            )
            VALUES (
                ?, ?, ?, 'Active', ?,
                ?, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), ?, ?,
                ?, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), 1
            )
            "#,
        )
        .bind(&plan_id)
        .bind(&node_id)
        .bind(&target_node_id)
        .bind(input.allow_workload_stop)
        .bind(&requested_by)
        .bind(&reason)
        .bind(&operation_id)
        .bind(&requested_by)
        .execute(&mut *tx)
        .await?;

        let plan = require_plan_on(&mut tx, &plan_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(NodeRehomePlanCreateOutcome {
            plan,
            reused: false,
        })
    }

    /// Add a per-VM entry to an unresolved plan; replaying the same
    /// `(plan_id, vm_id)` returns the existing entry unchanged.
    pub async fn add_entry(
        &self,
        input: &AddNodeRehomePlanEntryInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomeEntryCreateOutcome, StoreError> {
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let vm_id = required_trimmed("vm_id", &input.vm_id)?;
        let requested_by = optional_trimmed("requested_by", input.requested_by.as_deref())?;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        if plan.state_enum()?.is_terminal() {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan",
                id: plan_id,
                reason: format!("cannot add an entry to terminal plan state {}", plan.state),
            });
        }
        if let Some(existing) = fetch_entry_on(&mut tx, &plan_id, &vm_id).await? {
            return Ok(NodeRehomeEntryCreateOutcome {
                entry: existing,
                reused: true,
            });
        }
        ensure_vm_on_node_on(&mut tx, &vm_id, &plan.node_id).await?;

        sqlx::query(
            r#"
            INSERT INTO node_rehome_plan_entries (
                plan_id, vm_id, state, requested_by, updated_by,
                created_at, updated_at, generation
            )
            VALUES (
                ?, ?, 'Pending', ?, ?,
                strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), 1
            )
            "#,
        )
        .bind(&plan_id)
        .bind(&vm_id)
        .bind(&requested_by)
        .bind(&requested_by)
        .execute(&mut *tx)
        .await?;

        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(NodeRehomeEntryCreateOutcome {
            entry,
            reused: false,
        })
    }

    pub async fn get_plan(&self, plan_id: &str) -> Result<Option<NodeRehomePlanRow>, StoreError> {
        let sql = format!("SELECT {PLAN_COLUMNS} FROM node_rehome_plans WHERE plan_id = ?");
        let row = sqlx::query_as::<_, NodeRehomePlanRow>(sqlx::AssertSqlSafe(sql))
            .bind(plan_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    pub async fn get_entry(
        &self,
        plan_id: &str,
        vm_id: &str,
    ) -> Result<Option<NodeRehomePlanEntryRow>, StoreError> {
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM node_rehome_plan_entries \
             WHERE plan_id = ? AND vm_id = ?"
        );
        let row = sqlx::query_as::<_, NodeRehomePlanEntryRow>(sqlx::AssertSqlSafe(sql))
            .bind(plan_id)
            .bind(vm_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    /// Additive read-only lookup of the exact plan/entry bound to one Core
    /// migration id. Returns `None` for ordinary (non-re-home) migrations; an
    /// inconsistent/ambiguous binding fails closed instead of guessing.
    pub async fn find_bound_entry_for_migration(
        &self,
        migration_id: &str,
    ) -> Result<Option<(NodeRehomePlanRow, NodeRehomePlanEntryRow)>, StoreError> {
        let migration_id = migration_id.trim();
        if migration_id.is_empty() {
            return Ok(None);
        }
        let entry_sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM node_rehome_plan_entries \
             WHERE migration_id = ? ORDER BY created_at ASC, plan_id ASC, vm_id ASC"
        );
        let mut entries =
            sqlx::query_as::<_, NodeRehomePlanEntryRow>(sqlx::AssertSqlSafe(entry_sql))
                .bind(migration_id)
                .fetch_all(&self.pool)
                .await?;
        if entries.len() > 1 {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan_entry",
                id: migration_id.to_string(),
                reason: "multiple re-home entries claim the same migration_id".to_string(),
            });
        }
        let Some(entry) = entries.pop() else {
            return Ok(None);
        };
        let plan = self
            .get_plan(&entry.plan_id)
            .await?
            .ok_or_else(|| StoreError::NotFound {
                entity: "node_rehome_plan",
                id: entry.plan_id.clone(),
            })?;
        Ok(Some((plan, entry)))
    }

    pub async fn find_unresolved_plan_for_node(
        &self,
        node_id: &str,
    ) -> Result<Option<NodeRehomePlanRow>, StoreError> {
        let sql = format!(
            "SELECT {PLAN_COLUMNS} FROM node_rehome_plans \
             WHERE node_id = ? AND state IN ('Active', 'Blocked', 'NeedsAttention')"
        );
        let row = sqlx::query_as::<_, NodeRehomePlanRow>(sqlx::AssertSqlSafe(sql))
            .bind(node_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    pub async fn list_plans_for_node(
        &self,
        node_id: &str,
    ) -> Result<Vec<NodeRehomePlanRow>, StoreError> {
        let sql = format!(
            "SELECT {PLAN_COLUMNS} FROM node_rehome_plans \
             WHERE node_id = ? ORDER BY created_at DESC, plan_id ASC"
        );
        let rows = sqlx::query_as::<_, NodeRehomePlanRow>(sqlx::AssertSqlSafe(sql))
            .bind(node_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Count all persisted plans for a node without loading their rows.
    pub async fn count_plans_for_node(&self, node_id: &str) -> Result<i64, StoreError> {
        let node_id = required_trimmed("node_id", node_id)?;
        let count = sqlx::query_scalar("SELECT COUNT(*) FROM node_rehome_plans WHERE node_id = ?")
            .bind(&node_id)
            .fetch_one(&self.pool)
            .await?;
        Ok(count)
    }

    /// Bounded version of [`Self::list_plans_for_node`] with the same
    /// deterministic newest-first order. Non-positive limits return an empty
    /// page.
    pub async fn list_plans_for_node_limited(
        &self,
        node_id: &str,
        limit: i64,
    ) -> Result<Vec<NodeRehomePlanRow>, StoreError> {
        let node_id = required_trimmed("node_id", node_id)?;
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT {PLAN_COLUMNS} FROM node_rehome_plans \
             WHERE node_id = ? ORDER BY created_at DESC, plan_id ASC LIMIT ?"
        );
        let rows = sqlx::query_as::<_, NodeRehomePlanRow>(sqlx::AssertSqlSafe(sql))
            .bind(&node_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    pub async fn list_unresolved_plans(&self) -> Result<Vec<NodeRehomePlanRow>, StoreError> {
        let sql = format!(
            "SELECT {PLAN_COLUMNS} FROM node_rehome_plans \
             WHERE state IN ('Active', 'Blocked', 'NeedsAttention') \
             ORDER BY updated_at ASC, plan_id ASC"
        );
        let rows = sqlx::query_as::<_, NodeRehomePlanRow>(sqlx::AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    pub async fn list_entries_for_plan(
        &self,
        plan_id: &str,
    ) -> Result<Vec<NodeRehomePlanEntryRow>, StoreError> {
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM node_rehome_plan_entries \
             WHERE plan_id = ? ORDER BY created_at ASC, vm_id ASC"
        );
        let rows = sqlx::query_as::<_, NodeRehomePlanEntryRow>(sqlx::AssertSqlSafe(sql))
            .bind(plan_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Bounded version of [`Self::list_entries_for_plan`] with the same
    /// deterministic `(created_at, vm_id)` order. Non-positive limits return
    /// an empty page.
    pub async fn list_entries_for_plan_limited(
        &self,
        plan_id: &str,
        limit: i64,
    ) -> Result<Vec<NodeRehomePlanEntryRow>, StoreError> {
        let plan_id = required_trimmed("plan_id", plan_id)?;
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM node_rehome_plan_entries \
             WHERE plan_id = ? ORDER BY created_at ASC, vm_id ASC LIMIT ?"
        );
        let rows = sqlx::query_as::<_, NodeRehomePlanEntryRow>(sqlx::AssertSqlSafe(sql))
            .bind(&plan_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Count all entries for a plan without loading their rows.
    pub async fn count_entries_for_plan(&self, plan_id: &str) -> Result<i64, StoreError> {
        let plan_id = required_trimmed("plan_id", plan_id)?;
        let count =
            sqlx::query_scalar("SELECT COUNT(*) FROM node_rehome_plan_entries WHERE plan_id = ?")
                .bind(&plan_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(count)
    }

    /// Actionable-only bounded convergence page. `Pending`/`Blocked` entries
    /// are deliberately excluded so large waiting sets cannot starve
    /// `Preflighting`, `Migrating`, or `NeedsAttention` convergence work.
    pub async fn list_actionable_convergence_candidates_page(
        &self,
        after: Option<&NodeRehomeConvergenceCursor>,
        limit: i64,
    ) -> Result<Vec<NodeRehomeConvergenceCandidate>, StoreError> {
        if !(1..=1000).contains(&limit) {
            return Err(invalid("limit must be 1..=1000"));
        }
        let select = r#"
            SELECT p.plan_id, p.node_id, p.state AS plan_state,
                   p.generation AS plan_generation,
                   e.vm_id, e.state AS entry_state,
                   e.generation AS entry_generation,
                   e.migration_id, e.destination_node_id,
                   e.updated_at AS entry_updated_at
            FROM node_rehome_plan_entries e
            JOIN node_rehome_plans p ON p.plan_id = e.plan_id
            WHERE e.state IN ('Preflighting', 'Migrating', 'NeedsAttention')
        "#;
        let rows = if let Some(cursor) = after {
            let sql = format!(
                "{select}
                 AND (
                     e.updated_at > ?
                     OR (e.updated_at = ? AND p.plan_id > ?)
                     OR (e.updated_at = ? AND p.plan_id = ? AND e.vm_id > ?)
                 )
                 ORDER BY e.updated_at ASC, p.plan_id ASC, e.vm_id ASC
                 LIMIT ?"
            );
            sqlx::query_as::<_, NodeRehomeConvergenceCandidate>(sqlx::AssertSqlSafe(sql))
                .bind(&cursor.entry_updated_at)
                .bind(&cursor.entry_updated_at)
                .bind(&cursor.plan_id)
                .bind(&cursor.entry_updated_at)
                .bind(&cursor.plan_id)
                .bind(&cursor.vm_id)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
        } else {
            let sql = format!(
                "{select}
                 ORDER BY e.updated_at ASC, p.plan_id ASC, e.vm_id ASC
                 LIMIT ?"
            );
            sqlx::query_as::<_, NodeRehomeConvergenceCandidate>(sqlx::AssertSqlSafe(sql))
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
        };
        Ok(rows)
    }

    /// Bounded unresolved-plan page ordered by `(updated_at, plan_id)`.
    pub async fn list_unresolved_plans_page(
        &self,
        after: Option<&NodeRehomePlanListCursor>,
        limit: i64,
    ) -> Result<Vec<NodeRehomePlanRow>, StoreError> {
        if !(1..=1000).contains(&limit) {
            return Err(invalid("limit must be 1..=1000"));
        }
        let rows = if let Some(cursor) = after {
            let sql = format!(
                "SELECT {PLAN_COLUMNS} FROM node_rehome_plans \
                 WHERE state IN ('Active', 'Blocked', 'NeedsAttention') \
                   AND (updated_at > ? OR (updated_at = ? AND plan_id > ?)) \
                 ORDER BY updated_at ASC, plan_id ASC LIMIT ?"
            );
            sqlx::query_as::<_, NodeRehomePlanRow>(sqlx::AssertSqlSafe(sql))
                .bind(&cursor.updated_at)
                .bind(&cursor.updated_at)
                .bind(&cursor.plan_id)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
        } else {
            let sql = format!(
                "SELECT {PLAN_COLUMNS} FROM node_rehome_plans \
                 WHERE state IN ('Active', 'Blocked', 'NeedsAttention') \
                 ORDER BY updated_at ASC, plan_id ASC LIMIT ?"
            );
            sqlx::query_as::<_, NodeRehomePlanRow>(sqlx::AssertSqlSafe(sql))
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
        };
        Ok(rows)
    }

    /// Bounded per-plan entry page ordered by `(created_at, vm_id)`.
    pub async fn list_entries_for_plan_page(
        &self,
        plan_id: &str,
        after: Option<&NodeRehomePlanEntryCursor>,
        limit: i64,
    ) -> Result<Vec<NodeRehomePlanEntryRow>, StoreError> {
        let plan_id = required_trimmed("plan_id", plan_id)?;
        if !(1..=1000).contains(&limit) {
            return Err(invalid("limit must be 1..=1000"));
        }
        let rows = if let Some(cursor) = after {
            let sql = format!(
                "SELECT {ENTRY_COLUMNS} FROM node_rehome_plan_entries \
                 WHERE plan_id = ? \
                   AND (created_at > ? OR (created_at = ? AND vm_id > ?)) \
                 ORDER BY created_at ASC, vm_id ASC LIMIT ?"
            );
            sqlx::query_as::<_, NodeRehomePlanEntryRow>(sqlx::AssertSqlSafe(sql))
                .bind(&plan_id)
                .bind(&cursor.created_at)
                .bind(&cursor.created_at)
                .bind(&cursor.vm_id)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
        } else {
            let sql = format!(
                "SELECT {ENTRY_COLUMNS} FROM node_rehome_plan_entries \
                 WHERE plan_id = ? ORDER BY created_at ASC, vm_id ASC LIMIT ?"
            );
            sqlx::query_as::<_, NodeRehomePlanEntryRow>(sqlx::AssertSqlSafe(sql))
                .bind(&plan_id)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
        };
        Ok(rows)
    }

    pub async fn list_entries_for_vm(
        &self,
        vm_id: &str,
    ) -> Result<Vec<NodeRehomePlanEntryRow>, StoreError> {
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM node_rehome_plan_entries \
             WHERE vm_id = ? ORDER BY created_at DESC, plan_id ASC"
        );
        let rows = sqlx::query_as::<_, NodeRehomePlanEntryRow>(sqlx::AssertSqlSafe(sql))
            .bind(vm_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    pub async fn list_entries_needing_attention(
        &self,
    ) -> Result<Vec<NodeRehomePlanEntryRow>, StoreError> {
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM node_rehome_plan_entries \
             WHERE state = 'NeedsAttention' ORDER BY updated_at ASC, plan_id ASC, vm_id ASC"
        );
        let rows = sqlx::query_as::<_, NodeRehomePlanEntryRow>(sqlx::AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }
}

impl NodeRehomeRepository {
    pub async fn mark_plan_blocked(
        &self,
        input: &MarkNodeRehomePlanBlockedInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomePlanRow, StoreError> {
        if input.expected_state != NodeRehomePlanState::Active {
            return Err(invalid("only an Active plan can transition to Blocked"));
        }
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let refusal_code = required_trimmed("refusal_code", &input.refusal_code)?;
        let refusal_reason = required_trimmed("refusal_reason", &input.refusal_reason)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        ensure_plan_cas(&plan, input.expected_state, input.expected_generation)?;
        let updated = sqlx::query(
            r#"
            UPDATE node_rehome_plans
               SET state = 'Blocked',
                   refusal_code = ?,
                   refusal_reason = ?,
                   error_message = NULL,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND state = ?
               AND generation = ?
            "#,
        )
        .bind(&refusal_code)
        .bind(&refusal_reason)
        .bind(&actor)
        .bind(&plan_id)
        .bind(input.expected_state.as_str())
        .bind(input.expected_generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan",
                id: plan_id,
                current: plan.generation,
                expected: input.expected_generation,
            });
        }
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(plan)
    }

    pub async fn mark_plan_needs_attention(
        &self,
        input: &MarkNodeRehomePlanNeedsAttentionInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomePlanRow, StoreError> {
        if !matches!(
            input.expected_state,
            NodeRehomePlanState::Active | NodeRehomePlanState::Blocked
        ) {
            return Err(invalid(
                "only an Active or Blocked plan can transition to NeedsAttention",
            ));
        }
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let refusal_code = optional_trimmed("refusal_code", input.refusal_code.as_deref())?;
        let refusal_reason = required_trimmed("refusal_reason", &input.refusal_reason)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        ensure_plan_cas(&plan, input.expected_state, input.expected_generation)?;
        let updated = sqlx::query(
            r#"
            UPDATE node_rehome_plans
               SET state = 'NeedsAttention',
                   refusal_code = ?,
                   refusal_reason = ?,
                   error_message = ?,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND state = ?
               AND generation = ?
            "#,
        )
        .bind(&refusal_code)
        .bind(&refusal_reason)
        .bind(&refusal_reason)
        .bind(&actor)
        .bind(&plan_id)
        .bind(input.expected_state.as_str())
        .bind(input.expected_generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan",
                id: plan_id,
                current: plan.generation,
                expected: input.expected_generation,
            });
        }
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(plan)
    }

    pub async fn resolve_plan(
        &self,
        input: &ResolveNodeRehomePlanInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomePlanRow, StoreError> {
        if input.expected_state != NodeRehomePlanState::NeedsAttention {
            return Err(invalid("resolve_plan requires a NeedsAttention plan"));
        }
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let reason = required_trimmed("reason", &input.reason)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        ensure_plan_cas(&plan, input.expected_state, input.expected_generation)?;
        let updated = sqlx::query(
            r#"
            UPDATE node_rehome_plans
               SET state = 'Active',
                   refusal_code = NULL,
                   refusal_reason = NULL,
                   error_message = NULL,
                   resolved_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   resolved_by = ?,
                   resolution_reason = ?,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND state = 'NeedsAttention'
               AND generation = ?
            "#,
        )
        .bind(&actor)
        .bind(&reason)
        .bind(&actor)
        .bind(&plan_id)
        .bind(input.expected_generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan",
                id: plan_id,
                current: plan.generation,
                expected: input.expected_generation,
            });
        }
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(plan)
    }

    pub async fn resume_plan(
        &self,
        input: &ResumeNodeRehomePlanInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomePlanRow, StoreError> {
        if !matches!(
            input.expected_state,
            NodeRehomePlanState::Blocked | NodeRehomePlanState::NeedsAttention
        ) {
            return Err(invalid(
                "resume_plan requires a Blocked or NeedsAttention plan",
            ));
        }
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let reason = required_trimmed("reason", &input.reason)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        ensure_plan_cas(&plan, input.expected_state, input.expected_generation)?;
        let updated = sqlx::query(
            r#"
            UPDATE node_rehome_plans
               SET state = 'Active',
                   refusal_code = NULL,
                   refusal_reason = NULL,
                   error_message = NULL,
                   resumed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   resumed_by = ?,
                   resume_reason = ?,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND state = ?
               AND generation = ?
            "#,
        )
        .bind(&actor)
        .bind(&reason)
        .bind(&actor)
        .bind(&plan_id)
        .bind(input.expected_state.as_str())
        .bind(input.expected_generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan",
                id: plan_id,
                current: plan.generation,
                expected: input.expected_generation,
            });
        }
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(plan)
    }

    /// Explicitly cancel the plan and all pre-send entries that have not been
    /// journaled (`Pending`/`Preflighting`/`Blocked`). An already `Migrating`
    /// entry is left untouched for its own safe migration cancel/completion/
    /// `NeedsAttention` rules; a `NeedsAttention` entry is never auto-cancelled
    /// or auto-rolled-back.
    pub async fn cancel_plan(
        &self,
        input: &CancelNodeRehomePlanInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomePlanRow, StoreError> {
        if !input.expected_state.is_unresolved() {
            return Err(invalid(
                "only an Active, Blocked, or NeedsAttention plan can be cancelled",
            ));
        }
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let reason = required_trimmed("reason", &input.reason)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        ensure_plan_cas(&plan, input.expected_state, input.expected_generation)?;

        sqlx::query(
            r#"
            UPDATE node_rehome_plan_entries
               SET state = 'Cancelled',
                   cancelled_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   cancelled_by = ?,
                   cancel_reason = ?,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND state IN ('Pending', 'Preflighting', 'Blocked')
            "#,
        )
        .bind(&actor)
        .bind(&reason)
        .bind(&actor)
        .bind(&plan_id)
        .execute(&mut *tx)
        .await?;

        let updated = sqlx::query(
            r#"
            UPDATE node_rehome_plans
               SET state = 'Cancelled',
                   cancel_requested_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   cancel_requested_by = ?,
                   cancel_reason = ?,
                   cancelled_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   cancelled_by = ?,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND state = ?
               AND generation = ?
            "#,
        )
        .bind(&actor)
        .bind(&reason)
        .bind(&actor)
        .bind(&actor)
        .bind(&plan_id)
        .bind(input.expected_state.as_str())
        .bind(input.expected_generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan",
                id: plan_id,
                current: plan.generation,
                expected: input.expected_generation,
            });
        }
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(plan)
    }

    /// Complete the plan only with a fresh server-recorded node-empty proof
    /// and only when every entry is `Completed` or `Cancelled`.
    pub async fn complete_plan(
        &self,
        input: &CompleteNodeRehomePlanInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomePlanRow, StoreError> {
        if !matches!(
            input.expected_state,
            NodeRehomePlanState::Active | NodeRehomePlanState::Blocked
        ) {
            return Err(invalid(
                "only an Active or Blocked plan can be completed; resolve NeedsAttention first",
            ));
        }
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        if input.proof.evidence_json.trim().is_empty() {
            return Err(invalid("node-empty proof evidence_json must not be empty"));
        }
        if input.proof.evidence_json.len() > 16 * 1024 {
            return Err(invalid(
                "node-empty proof evidence_json must be at most 16 KiB",
            ));
        }
        serde_json::from_str::<serde_json::Value>(&input.proof.evidence_json).map_err(|error| {
            invalid(format!(
                "node-empty proof evidence_json must be valid JSON: {error}"
            ))
        })?;
        if input.proof.observed_at_ms <= 0 {
            return Err(invalid("node-empty proof observed_at_ms must be positive"));
        }
        let now_ms = chv_common::now_unix_ms();
        if input.proof.observed_at_ms > now_ms + NODE_REHOME_PROOF_FUTURE_SKEW_MS {
            return Err(invalid("node-empty proof observed_at_ms is in the future"));
        }
        if now_ms - input.proof.observed_at_ms > NODE_REHOME_PROOF_MAX_AGE_MS {
            return Err(invalid(format!(
                "node-empty proof is stale (max age {NODE_REHOME_PROOF_MAX_AGE_MS} ms)"
            )));
        }
        let fresh_until_ms = input
            .proof
            .observed_at_ms
            .saturating_add(NODE_REHOME_PROOF_MAX_AGE_MS);

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        ensure_plan_cas(&plan, input.expected_state, input.expected_generation)?;

        let unsettled: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*) FROM node_rehome_plan_entries
             WHERE plan_id = ?
               AND state NOT IN ('Completed', 'Cancelled')
            "#,
        )
        .bind(&plan_id)
        .fetch_one(&mut *tx)
        .await?;
        if unsettled > 0 {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan",
                id: plan_id,
                reason: format!(
                    "plan has {unsettled} entry/entries outside Completed/Cancelled; node-empty proof cannot complete it"
                ),
            });
        }

        let updated = sqlx::query(
            r#"
            UPDATE node_rehome_plans
               SET state = 'Completed',
                   node_empty_proof_observed_at_ms = ?,
                   node_empty_proof_recorded_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   node_empty_proof_fresh_until_ms = ?,
                   node_empty_proof_evidence_json = ?,
                   completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND state = ?
               AND generation = ?
            "#,
        )
        .bind(input.proof.observed_at_ms)
        .bind(fresh_until_ms)
        .bind(input.proof.evidence_json.trim())
        .bind(&actor)
        .bind(&plan_id)
        .bind(input.expected_state.as_str())
        .bind(input.expected_generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan",
                id: plan_id,
                current: plan.generation,
                expected: input.expected_generation,
            });
        }
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(plan)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRehomeEntryAttentionOutcome {
    pub entry: NodeRehomePlanEntryRow,
    pub plan: NodeRehomePlanRow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRehomeConvergenceOutcome {
    pub entry: NodeRehomePlanEntryRow,
    pub plan: NodeRehomePlanRow,
    pub derived_state: NodeRehomeEntryState,
    /// `false` when the entry/plan rows already matched the derived truth.
    pub mutated: bool,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct LinkedMigrationRow {
    migration_id: String,
    operation_id: String,
    vm_id: String,
    source_node_id: String,
    destination_node_id: String,
    phase: String,
    migration_lane: String,
    source_expected_vm_version: Option<i64>,
    destination_expected_vm_version: Option<i64>,
    core_placement_generation: Option<i64>,
    core_handoff_epoch: Option<i64>,
    send_invoked_at: Option<String>,
    destination_receiver_ready_at: Option<String>,
    destination_activation_observed_at: Option<String>,
    destination_promoted_at: Option<String>,
    core_cleanup_pending: i64,
    core_cancel_state: String,
    error_message: Option<String>,
}

async fn fetch_linked_migration_on(
    conn: &mut SqliteConnection,
    migration_id: &str,
) -> Result<Option<LinkedMigrationRow>, StoreError> {
    let row = sqlx::query_as::<_, LinkedMigrationRow>(
        r#"
        SELECT migration_id, operation_id, vm_id, source_node_id,
               destination_node_id, phase, migration_lane,
               source_expected_vm_version, destination_expected_vm_version,
               core_placement_generation, core_handoff_epoch,
               send_invoked_at, destination_receiver_ready_at,
               destination_activation_observed_at, destination_promoted_at,
               core_cleanup_pending, core_cancel_state, error_message
        FROM migrations
        WHERE migration_id = ?
        "#,
    )
    .bind(migration_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row)
}

fn validate_bound_migration(
    plan: &NodeRehomePlanRow,
    entry: &NodeRehomePlanEntryRow,
    migration: &LinkedMigrationRow,
) -> Result<(), StoreError> {
    if migration.migration_lane != "core" {
        return Err(StoreError::Conflict {
            entity: "node_rehome_plan_entry",
            id: entry_id(&entry.plan_id, &entry.vm_id),
            reason: format!(
                "linked migration {} is not on the explicit core lane",
                migration.migration_id
            ),
        });
    }
    let mismatch = migration.vm_id != entry.vm_id
        || migration.source_node_id != plan.node_id
        || Some(migration.migration_id.as_str()) != entry.migration_id.as_deref()
        || Some(migration.operation_id.as_str()) != entry.operation_id.as_deref()
        || Some(migration.destination_node_id.as_str()) != entry.destination_node_id.as_deref()
        || migration.source_expected_vm_version != entry.source_expected_vm_version
        || migration.destination_expected_vm_version != entry.destination_expected_vm_version
        || migration.core_placement_generation != entry.placement_generation
        || migration.core_handoff_epoch != entry.handoff_epoch;
    if mismatch {
        return Err(StoreError::Conflict {
            entity: "node_rehome_plan_entry",
            id: entry_id(&entry.plan_id, &entry.vm_id),
            reason: format!(
                "linked migration {} fences/identity do not match the bound entry",
                migration.migration_id
            ),
        });
    }
    Ok(())
}

impl NodeRehomeRepository {
    /// Reserve the plan's single in-flight slot by moving a `Pending` entry to
    /// `Preflighting`. Refused unless the plan is `Active` and no other entry
    /// is in flight.
    pub async fn start_entry_preflight(
        &self,
        input: &StartNodeRehomeEntryPreflightInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomePlanEntryRow, StoreError> {
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let vm_id = required_trimmed("vm_id", &input.vm_id)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        plan_requires_attention(&plan)?;
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        ensure_entry_generation(&entry, input.expected_generation)?;
        let current = entry.state_enum()?;
        if current != NodeRehomeEntryState::Pending {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                reason: format!("only Pending can enter Preflighting; current state {current}"),
            });
        }
        let other_in_flight: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*) FROM node_rehome_plan_entries
             WHERE plan_id = ?
               AND vm_id <> ?
               AND state IN ('Preflighting', 'Migrating')
            "#,
        )
        .bind(&plan_id)
        .bind(&vm_id)
        .fetch_one(&mut *tx)
        .await?;
        if other_in_flight > 0 {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan",
                id: plan_id,
                reason:
                    "plan already has an in-flight entry; only one re-home attempt may be in flight"
                        .to_string(),
            });
        }
        let updated = sqlx::query(
            r#"
            UPDATE node_rehome_plan_entries
               SET state = 'Preflighting',
                   started_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   refusal_code = NULL,
                   refusal_reason = NULL,
                   error_message = NULL,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND vm_id = ?
               AND state = 'Pending'
               AND generation = ?
            "#,
        )
        .bind(&actor)
        .bind(&plan_id)
        .bind(&vm_id)
        .bind(input.expected_generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                current: entry.generation,
                expected: input.expected_generation,
            });
        }
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(entry)
    }

    /// Record a per-VM preflight refusal. The entry leaves the in-flight slot
    /// with a typed code/reason and no migration was journaled; the VM remains
    /// untouched/running.
    pub async fn block_entry(
        &self,
        input: &BlockNodeRehomeEntryInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomePlanEntryRow, StoreError> {
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let vm_id = required_trimmed("vm_id", &input.vm_id)?;
        let refusal_code = required_trimmed("refusal_code", &input.refusal_code)?;
        let refusal_reason = required_trimmed("refusal_reason", &input.refusal_reason)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        if plan.state_enum()?.is_terminal() {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan",
                id: plan_id,
                reason: format!("plan is terminal ({})", plan.state),
            });
        }
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        ensure_entry_generation(&entry, input.expected_generation)?;
        let current = entry.state_enum()?;
        if current != NodeRehomeEntryState::Preflighting {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                reason: format!("only Preflighting can be blocked; current state {current}"),
            });
        }
        let updated = sqlx::query(
            r#"
            UPDATE node_rehome_plan_entries
               SET state = 'Blocked',
                   refusal_code = ?,
                   refusal_reason = ?,
                   error_message = NULL,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND vm_id = ?
               AND state = 'Preflighting'
               AND generation = ?
            "#,
        )
        .bind(&refusal_code)
        .bind(&refusal_reason)
        .bind(&actor)
        .bind(&plan_id)
        .bind(&vm_id)
        .bind(input.expected_generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                current: entry.generation,
                expected: input.expected_generation,
            });
        }
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(entry)
    }

    /// Bind the journaled P7-5 Core migration to a `Preflighting` entry and
    /// move it to `Migrating` with immutable identity/fence links validated
    /// against the actual `migrations` row.
    pub async fn bind_entry_migration(
        &self,
        input: &BindNodeRehomeMigrationInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomePlanEntryRow, StoreError> {
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let vm_id = required_trimmed("vm_id", &input.vm_id)?;
        let destination_node_id =
            required_trimmed("destination_node_id", &input.destination_node_id)?;
        let migration_id = required_trimmed("migration_id", &input.migration_id)?;
        let operation_id = required_trimmed("operation_id", &input.operation_id)?;
        let placement_generation =
            positive_i64("placement_generation", input.placement_generation)?;
        let source_version = positive_i64(
            "source_expected_vm_version",
            input.source_expected_vm_version,
        )?;
        let destination_version = positive_i64(
            "destination_expected_vm_version",
            input.destination_expected_vm_version,
        )?;
        let handoff_epoch = positive_i64("handoff_epoch", input.handoff_epoch)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        if let Some(report) = input.preflight_report_json.as_deref() {
            if report.trim().is_empty() || report.len() > 16 * 1024 {
                return Err(invalid(
                    "preflight_report_json must be 1..=16384 bytes when present",
                ));
            }
            serde_json::from_str::<serde_json::Value>(report).map_err(|error| {
                invalid(format!("preflight_report_json must be valid JSON: {error}"))
            })?;
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        plan_requires_attention(&plan)?;
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        ensure_entry_generation(&entry, input.expected_generation)?;
        let current = entry.state_enum()?;
        if current != NodeRehomeEntryState::Preflighting {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                reason: format!("only Preflighting can bind a migration; current state {current}"),
            });
        }
        if destination_node_id == plan.node_id {
            return Err(invalid(
                "migration destination_node_id must differ from the source node",
            ));
        }
        if let Some(explicit_target) = plan.target_node_id.as_deref() {
            if destination_node_id != explicit_target {
                return Err(StoreError::Conflict {
                    entity: "node_rehome_plan_entry",
                    id: entry_id(&plan_id, &vm_id),
                    reason: format!(
                        "destination {destination_node_id} does not match explicit plan target {explicit_target}"
                    ),
                });
            }
        }
        let destination_row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT removed_at FROM nodes WHERE node_id = ?")
                .bind(&destination_node_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((destination_removed_at,)) = destination_row else {
            return Err(StoreError::NotFound {
                entity: "target_node",
                id: destination_node_id,
            });
        };
        if destination_removed_at.is_some() {
            return Err(StoreError::Conflict {
                entity: "target_node",
                id: destination_node_id,
                reason: "destination node is removed".to_string(),
            });
        }
        let migration = fetch_linked_migration_on(&mut tx, &migration_id)
            .await?
            .ok_or_else(|| StoreError::NotFound {
                entity: "migration",
                id: migration_id.clone(),
            })?;
        if migration.migration_lane != "core" {
            return Err(StoreError::Conflict {
                entity: "migration",
                id: migration_id,
                reason: "re-home entries may bind only explicit core-lane migrations".to_string(),
            });
        }
        if matches!(
            migration.phase.as_str(),
            "Completed" | "Failed" | "RolledBack" | "NeedsAttention"
        ) {
            return Err(StoreError::Conflict {
                entity: "migration",
                id: migration_id,
                reason: format!(
                    "migration is already terminal ({}) before re-home binding",
                    migration.phase
                ),
            });
        }
        let fence_mismatch = migration.vm_id != vm_id
            || migration.operation_id != operation_id
            || migration.source_node_id != plan.node_id
            || migration.destination_node_id != destination_node_id
            || migration.source_expected_vm_version != Some(source_version)
            || migration.destination_expected_vm_version != Some(destination_version)
            || migration.core_placement_generation != Some(placement_generation)
            || migration.core_handoff_epoch != Some(handoff_epoch);
        if fence_mismatch {
            return Err(StoreError::Conflict {
                entity: "migration",
                id: migration_id,
                reason: "Core migration identity/fences do not match the re-home binding request"
                    .to_string(),
            });
        }

        let updated = sqlx::query(
            r#"
            UPDATE node_rehome_plan_entries
               SET state = 'Migrating',
                   destination_node_id = ?,
                   migration_id = ?,
                   operation_id = ?,
                   placement_generation = ?,
                   source_expected_vm_version = ?,
                   destination_expected_vm_version = ?,
                   handoff_epoch = ?,
                   preflight_report_json = ?,
                   refusal_code = NULL,
                   refusal_reason = NULL,
                   error_message = NULL,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND vm_id = ?
               AND state = 'Preflighting'
               AND generation = ?
            "#,
        )
        .bind(&destination_node_id)
        .bind(&migration_id)
        .bind(&operation_id)
        .bind(placement_generation)
        .bind(source_version)
        .bind(destination_version)
        .bind(handoff_epoch)
        .bind(input.preflight_report_json.as_deref().map(str::trim))
        .bind(&actor)
        .bind(&plan_id)
        .bind(&vm_id)
        .bind(input.expected_generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                current: entry.generation,
                expected: input.expected_generation,
            });
        }
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(entry)
    }

    /// Deterministically park an in-flight entry and its non-terminal plan in
    /// `NeedsAttention`. Scheduling/claiming refuses until explicit operator
    /// resolution/resume.
    pub async fn mark_entry_needs_attention(
        &self,
        input: &MarkNodeRehomeEntryNeedsAttentionInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomeEntryAttentionOutcome, StoreError> {
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let vm_id = required_trimmed("vm_id", &input.vm_id)?;
        let refusal_code = optional_trimmed("refusal_code", input.refusal_code.as_deref())?;
        let refusal_reason = required_trimmed("refusal_reason", &input.refusal_reason)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        ensure_plan_generation(&plan, input.expected_plan_generation)?;
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        ensure_entry_generation(&entry, input.expected_entry_generation)?;
        let current = entry.state_enum()?;
        if !matches!(
            current,
            NodeRehomeEntryState::Preflighting | NodeRehomeEntryState::Migrating
        ) {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                reason: format!(
                    "only Preflighting or Migrating can enter NeedsAttention; current state {current}"
                ),
            });
        }

        let plan_state = plan.state_enum()?;
        if matches!(
            plan_state,
            NodeRehomePlanState::Active | NodeRehomePlanState::Blocked
        ) {
            sqlx::query(
                r#"
                UPDATE node_rehome_plans
                   SET state = 'NeedsAttention',
                       refusal_code = ?,
                       refusal_reason = ?,
                       error_message = ?,
                       updated_by = ?,
                       updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                       generation = generation + 1
                 WHERE plan_id = ?
                   AND generation = ?
                "#,
            )
            .bind(&refusal_code)
            .bind(&refusal_reason)
            .bind(&refusal_reason)
            .bind(&actor)
            .bind(&plan_id)
            .bind(input.expected_plan_generation)
            .execute(&mut *tx)
            .await?;
        }

        let updated = sqlx::query(
            r#"
            UPDATE node_rehome_plan_entries
               SET state = 'NeedsAttention',
                   refusal_code = ?,
                   refusal_reason = ?,
                   error_message = ?,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND vm_id = ?
               AND state IN ('Preflighting', 'Migrating')
               AND generation = ?
            "#,
        )
        .bind(&refusal_code)
        .bind(&refusal_reason)
        .bind(&refusal_reason)
        .bind(&actor)
        .bind(&plan_id)
        .bind(&vm_id)
        .bind(input.expected_entry_generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                current: entry.generation,
                expected: input.expected_entry_generation,
            });
        }
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(NodeRehomeEntryAttentionOutcome { entry, plan })
    }

    /// Explicitly cancel a pre-send entry (`Pending`/`Preflighting`/`Blocked`).
    /// A `Migrating` or `NeedsAttention` attempt is never cancelled here.
    pub async fn cancel_entry(
        &self,
        input: &CancelNodeRehomeEntryInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomePlanEntryRow, StoreError> {
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let vm_id = required_trimmed("vm_id", &input.vm_id)?;
        let reason = required_trimmed("reason", &input.reason)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        if plan.state_enum()?.is_terminal() {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan",
                id: plan_id,
                reason: format!("plan is terminal ({})", plan.state),
            });
        }
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        ensure_entry_generation(&entry, input.expected_generation)?;
        let current = entry.state_enum()?;
        if !matches!(
            current,
            NodeRehomeEntryState::Pending
                | NodeRehomeEntryState::Preflighting
                | NodeRehomeEntryState::Blocked
        ) {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                reason: format!(
                    "only Pending, Preflighting, or Blocked entries can be cancelled; current state {current}"
                ),
            });
        }
        let updated = sqlx::query(
            r#"
            UPDATE node_rehome_plan_entries
               SET state = 'Cancelled',
                   cancelled_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   cancelled_by = ?,
                   cancel_reason = ?,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND vm_id = ?
               AND state IN ('Pending', 'Preflighting', 'Blocked')
               AND generation = ?
            "#,
        )
        .bind(&actor)
        .bind(&reason)
        .bind(&actor)
        .bind(&plan_id)
        .bind(&vm_id)
        .bind(input.expected_generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                current: entry.generation,
                expected: input.expected_generation,
            });
        }
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(entry)
    }

    /// Explicit operator resolution of a `NeedsAttention` entry after
    /// inspection. It becomes `Failed` (never falsely `RolledBack`/`Completed`)
    /// and the plan remains `NeedsAttention` until separately resolved/resumed.
    pub async fn resolve_entry_attention(
        &self,
        input: &ResolveNodeRehomeEntryAttentionInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomeEntryAttentionOutcome, StoreError> {
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let vm_id = required_trimmed("vm_id", &input.vm_id)?;
        let reason = required_trimmed("reason", &input.reason)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        ensure_plan_generation(&plan, input.expected_plan_generation)?;
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        ensure_entry_generation(&entry, input.expected_entry_generation)?;
        let current = entry.state_enum()?;
        if current != NodeRehomeEntryState::NeedsAttention {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                reason: format!(
                    "only a NeedsAttention entry can be resolved; current state {current}"
                ),
            });
        }
        let updated = sqlx::query(
            r#"
            UPDATE node_rehome_plan_entries
               SET state = 'Failed',
                   resolved_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   resolved_by = ?,
                   resolution_reason = ?,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND vm_id = ?
               AND state = 'NeedsAttention'
               AND generation = ?
            "#,
        )
        .bind(&actor)
        .bind(&reason)
        .bind(&actor)
        .bind(&plan_id)
        .bind(&vm_id)
        .bind(input.expected_entry_generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                current: entry.generation,
                expected: input.expected_entry_generation,
            });
        }
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(NodeRehomeEntryAttentionOutcome { entry, plan })
    }

    /// Deterministically derive a `Migrating` entry's final outcome from the
    /// linked P7-5 Core migration row and durable proof markers. `NeedsAttention`
    /// atomically parks an Active/Blocked plan; never invents completion or
    /// rollback without the exact durable proof.
    pub async fn converge_entry_from_migration(
        &self,
        input: &ConvergeNodeRehomeEntryInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRehomeConvergenceOutcome, StoreError> {
        let plan_id = required_trimmed("plan_id", &input.plan_id)?;
        let vm_id = required_trimmed("vm_id", &input.vm_id)?;
        let actor = optional_trimmed("actor", input.actor.as_deref())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let plan = require_plan_on(&mut tx, &plan_id).await?;
        ensure_plan_generation(&plan, input.expected_plan_generation)?;
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        ensure_entry_generation(&entry, input.expected_entry_generation)?;
        let current = entry.state_enum()?;
        if !matches!(
            current,
            NodeRehomeEntryState::Migrating | NodeRehomeEntryState::NeedsAttention
        ) {
            return Err(StoreError::Conflict {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                reason: format!(
                    "only Migrating or NeedsAttention entries are converged from a migration; current state {current}"
                ),
            });
        }
        let migration_id = entry
            .migration_id
            .clone()
            .ok_or_else(|| StoreError::Conflict {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                reason: "entry is not bound to a migration".to_string(),
            })?;
        let migration = fetch_linked_migration_on(&mut tx, &migration_id)
            .await?
            .ok_or_else(|| StoreError::NotFound {
                entity: "migration",
                id: migration_id,
            })?;
        validate_bound_migration(&plan, &entry, &migration)?;

        let post_send = migration.send_invoked_at.is_some()
            || migration.destination_receiver_ready_at.is_some();
        let cleanup_pending = migration.core_cleanup_pending != 0;
        let cancel_attention = matches!(
            migration.core_cancel_state.as_str(),
            "needs_attention" | "blocked"
        );
        let migration_error = migration.error_message.clone().unwrap_or_else(|| {
            format!(
                "migration {} phase {}",
                migration.migration_id, migration.phase
            )
        });

        enum Derived {
            Keep,
            State(NodeRehomeEntryState, String, String),
        }
        let derived = match migration.phase.as_str() {
            "Completed" => {
                if migration.destination_receiver_ready_at.is_some()
                    && migration.destination_activation_observed_at.is_some()
                    && migration.destination_promoted_at.is_some()
                {
                    Derived::State(
                        NodeRehomeEntryState::Completed,
                        String::new(),
                        String::new(),
                    )
                } else {
                    Derived::State(
                        NodeRehomeEntryState::NeedsAttention,
                        "MIGRATION_COMPLETION_PROOF_MISSING".to_string(),
                        "Core migration row is Completed without receiver-ready, activation, and promotion proof"
                            .to_string(),
                    )
                }
            }
            "NeedsAttention" => Derived::State(
                NodeRehomeEntryState::NeedsAttention,
                "MIGRATION_NEEDS_ATTENTION".to_string(),
                migration_error.clone(),
            ),
            "Failed" | "RolledBack" => {
                if post_send || cleanup_pending || cancel_attention {
                    Derived::State(
                        NodeRehomeEntryState::NeedsAttention,
                        "MIGRATION_POST_SEND_AMBIGUOUS".to_string(),
                        migration_error.clone(),
                    )
                } else {
                    Derived::State(
                        NodeRehomeEntryState::RolledBack,
                        "MIGRATION_ROLLED_BACK".to_string(),
                        migration_error.clone(),
                    )
                }
            }
            _ => {
                if cleanup_pending || cancel_attention {
                    Derived::State(
                        NodeRehomeEntryState::NeedsAttention,
                        "MIGRATION_CANCEL_OR_CLEANUP_ATTENTION".to_string(),
                        migration_error.clone(),
                    )
                } else {
                    Derived::Keep
                }
            }
        };

        let (derived_state, refusal_code, refusal_reason) = match derived {
            Derived::Keep => {
                return Ok(NodeRehomeConvergenceOutcome {
                    derived_state: current,
                    entry,
                    plan,
                    mutated: false,
                });
            }
            Derived::State(state, code, reason) => (state, code, reason),
        };

        if current == NodeRehomeEntryState::NeedsAttention
            && derived_state != NodeRehomeEntryState::Completed
        {
            return Ok(NodeRehomeConvergenceOutcome {
                derived_state,
                entry,
                plan,
                mutated: false,
            });
        }
        if current == derived_state {
            return Ok(NodeRehomeConvergenceOutcome {
                derived_state,
                entry,
                plan,
                mutated: false,
            });
        }

        if derived_state == NodeRehomeEntryState::NeedsAttention {
            let plan_state = plan.state_enum()?;
            if matches!(
                plan_state,
                NodeRehomePlanState::Active | NodeRehomePlanState::Blocked
            ) {
                sqlx::query(
                    r#"
                    UPDATE node_rehome_plans
                       SET state = 'NeedsAttention',
                           refusal_code = ?,
                           refusal_reason = ?,
                           error_message = ?,
                           updated_by = ?,
                           updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                           generation = generation + 1
                     WHERE plan_id = ?
                       AND generation = ?
                    "#,
                )
                .bind(&refusal_code)
                .bind(&refusal_reason)
                .bind(&refusal_reason)
                .bind(&actor)
                .bind(&plan_id)
                .bind(input.expected_plan_generation)
                .execute(&mut *tx)
                .await?;
            }
        }

        let entry_error = error_for_state(derived_state, &refusal_reason, &migration_error);
        let entry_updated = sqlx::query(
            r#"
            UPDATE node_rehome_plan_entries
               SET state = ?,
                   refusal_code = CASE
                       WHEN ? = 'NeedsAttention' THEN ?
                       WHEN ? IN ('Completed', 'RolledBack') THEN NULL
                       ELSE refusal_code
                   END,
                   refusal_reason = CASE
                       WHEN ? = 'NeedsAttention' THEN ?
                       WHEN ? IN ('Completed', 'RolledBack') THEN NULL
                       ELSE refusal_reason
                   END,
                   error_message = CASE
                       WHEN ? = 'Completed' THEN NULL
                       WHEN ? = 'RolledBack' THEN ?
                       ELSE ?
                   END,
                   completed_at = CASE
                       WHEN ? = 'Completed' THEN strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                       ELSE completed_at
                   END,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   generation = generation + 1
             WHERE plan_id = ?
               AND vm_id = ?
               AND state = ?
               AND generation = ?
            "#,
        )
        .bind(derived_state.as_str())
        .bind(derived_state.as_str())
        .bind(&refusal_code)
        .bind(derived_state.as_str())
        .bind(derived_state.as_str())
        .bind(&refusal_reason)
        .bind(derived_state.as_str())
        .bind(derived_state.as_str())
        .bind(derived_state.as_str())
        .bind(&migration_error)
        .bind(&entry_error)
        .bind(derived_state.as_str())
        .bind(&actor)
        .bind(&plan_id)
        .bind(&vm_id)
        .bind(current.as_str())
        .bind(input.expected_entry_generation)
        .execute(&mut *tx)
        .await?;
        if entry_updated.rows_affected() != 1 {
            return Err(StoreError::StaleVersion {
                entity: "node_rehome_plan_entry",
                id: entry_id(&plan_id, &vm_id),
                current: entry.generation,
                expected: input.expected_entry_generation,
            });
        }

        let plan = require_plan_on(&mut tx, &plan_id).await?;
        let entry = require_entry_on(&mut tx, &plan_id, &vm_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(NodeRehomeConvergenceOutcome {
            entry,
            plan,
            derived_state,
            mutated: true,
        })
    }

    /// Restart/reaper scan of entries that still need deterministic
    /// convergence or explicit attention (oldest first).
    pub async fn list_convergence_candidates(
        &self,
        limit: i64,
    ) -> Result<Vec<NodeRehomeConvergenceCandidate>, StoreError> {
        if !(1..=1000).contains(&limit) {
            return Err(invalid("limit must be 1..=1000"));
        }
        let rows = sqlx::query_as::<_, NodeRehomeConvergenceCandidate>(
            r#"
            SELECT p.plan_id, p.node_id, p.state AS plan_state,
                   p.generation AS plan_generation,
                   e.vm_id, e.state AS entry_state,
                   e.generation AS entry_generation,
                   e.migration_id, e.destination_node_id,
                   e.updated_at AS entry_updated_at
            FROM node_rehome_plan_entries e
            JOIN node_rehome_plans p ON p.plan_id = e.plan_id
            WHERE e.state IN ('Preflighting', 'Migrating', 'NeedsAttention')
               OR (
                   e.state IN ('Pending', 'Blocked')
                   AND p.state IN ('Active', 'Blocked')
               )
            ORDER BY e.updated_at ASC, p.plan_id ASC, e.vm_id ASC
            LIMIT ?
            "#,
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Bounded aggregate status projection for one node. Read-only and fixed
    /// query count independent of the node's plan/entry history size.
    pub async fn inspect_node_summary(
        &self,
        node_id: &str,
    ) -> Result<NodeRehomeNodeSummary, StoreError> {
        let node_id = required_trimmed("node_id", node_id)?;
        let unresolved_plan = self.find_unresolved_plan_for_node(&node_id).await?;
        #[derive(sqlx::FromRow)]
        struct EntryCounts {
            blocked_entry_count: i64,
            needs_attention_entry_count: i64,
            in_flight_entry_count: i64,
        }
        let counts = sqlx::query_as::<_, EntryCounts>(
            r#"
            SELECT
                COALESCE(SUM(CASE WHEN e.state = 'Blocked' THEN 1 ELSE 0 END), 0)
                    AS blocked_entry_count,
                COALESCE(SUM(CASE WHEN e.state = 'NeedsAttention' THEN 1 ELSE 0 END), 0)
                    AS needs_attention_entry_count,
                COALESCE(SUM(CASE WHEN e.state IN ('Preflighting', 'Migrating') THEN 1 ELSE 0 END), 0)
                    AS in_flight_entry_count
            FROM node_rehome_plan_entries e
            JOIN node_rehome_plans p ON p.plan_id = e.plan_id
            WHERE p.node_id = ?
            "#,
        )
        .bind(&node_id)
        .fetch_one(&self.pool)
        .await?;
        let non_terminal_migration_count: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*) FROM migrations
             WHERE (source_node_id = ? OR destination_node_id = ?)
               AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
            "#,
        )
        .bind(&node_id)
        .bind(&node_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(NodeRehomeNodeSummary {
            node_id,
            unresolved_plan,
            blocked_entry_count: counts.blocked_entry_count,
            needs_attention_entry_count: counts.needs_attention_entry_count,
            in_flight_entry_count: counts.in_flight_entry_count,
            non_terminal_migration_count,
        })
    }

    /// Truthful refusal/observability projection for lifecycle and maintenance
    /// paths. Read-only; no node state is changed.
    pub async fn inspect_node_activity(
        &self,
        node_id: &str,
    ) -> Result<NodeRehomeNodeActivity, StoreError> {
        let node_id = required_trimmed("node_id", node_id)?;
        let unresolved_plan = self.find_unresolved_plan_for_node(&node_id).await?;
        let in_flight_sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM node_rehome_plan_entries e \
             WHERE e.plan_id IN (SELECT plan_id FROM node_rehome_plans WHERE node_id = ?) \
               AND e.state IN ('Preflighting', 'Migrating') \
             ORDER BY e.updated_at ASC, e.plan_id ASC, e.vm_id ASC"
        );
        let in_flight_entries =
            sqlx::query_as::<_, NodeRehomePlanEntryRow>(sqlx::AssertSqlSafe(in_flight_sql))
                .bind(&node_id)
                .fetch_all(&self.pool)
                .await?;
        let attention_sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM node_rehome_plan_entries e \
             WHERE e.plan_id IN (SELECT plan_id FROM node_rehome_plans WHERE node_id = ?) \
               AND e.state = 'NeedsAttention' \
             ORDER BY e.updated_at ASC, e.plan_id ASC, e.vm_id ASC"
        );
        let needs_attention_entries =
            sqlx::query_as::<_, NodeRehomePlanEntryRow>(sqlx::AssertSqlSafe(attention_sql))
                .bind(&node_id)
                .fetch_all(&self.pool)
                .await?;
        let non_terminal_migration_ids: Vec<String> = sqlx::query_scalar(
            r#"
            SELECT migration_id FROM migrations
             WHERE (source_node_id = ? OR destination_node_id = ?)
               AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
             ORDER BY migration_id ASC
            "#,
        )
        .bind(&node_id)
        .bind(&node_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(NodeRehomeNodeActivity {
            node_id,
            unresolved_plan,
            in_flight_entries,
            needs_attention_entries,
            non_terminal_migration_ids,
        })
    }
}

fn error_for_state(
    derived: NodeRehomeEntryState,
    refusal_reason: &str,
    migration_error: &str,
) -> String {
    match derived {
        NodeRehomeEntryState::NeedsAttention => refusal_reason.to_string(),
        NodeRehomeEntryState::RolledBack => migration_error.to_string(),
        NodeRehomeEntryState::Completed => String::new(),
        _ => refusal_reason.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit_log::AuditLogInsert;
    use crate::test_util::TestDb;
    use sha2::{Digest, Sha256};
    use std::path::PathBuf;
    use std::str::FromStr;

    const SRC: &str = "node-src";
    const DST: &str = "node-dst";
    const SRC_VER: i64 = 7;
    const DST_VER: i64 = 7;
    const PLACEMENT_GEN: i64 = 3;
    const HANDOFF_EPOCH: i64 = 4;

    async fn seed_node(pool: &StorePool, node_id: &str) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
            .bind(node_id)
            .bind(node_id)
            .bind(node_id)
            .execute(pool)
            .await
            .expect("seed node");
        sqlx::query(
            "INSERT INTO node_desired_state (node_id, desired_generation, desired_state) \
             VALUES (?, 1, 'Draining')",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .expect("seed node desired state");
    }

    async fn seed_vm(pool: &StorePool, vm_id: &str, node_id: &str) {
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
            .bind(vm_id)
            .bind(node_id)
            .bind(vm_id)
            .execute(pool)
            .await
            .expect("seed vm");
    }

    async fn seed_core_migration(
        pool: &StorePool,
        migration_id: &str,
        vm_id: &str,
        source_node_id: &str,
        destination_node_id: &str,
    ) -> String {
        let operation_id = format!("op-{migration_id}");
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES (?, ?, 'vm', ?, 'MigrateVm', 'Accepted',
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .bind(&operation_id)
        .bind(format!("idem-{migration_id}"))
        .bind(vm_id)
        .execute(pool)
        .await
        .expect("seed operation");
        let now_ms = chv_common::now_unix_ms();
        sqlx::query(
            r#"INSERT INTO migrations (
                   migration_id, operation_id, vm_id, source_node_id,
                   destination_node_id, phase, mode, migration_lane,
                   source_expected_vm_version, destination_expected_vm_version,
                   core_placement_generation, core_handoff_epoch,
                   source_core_operation_id, destination_core_operation_id,
                   cancel_source_core_operation_id,
                   cancel_destination_core_operation_id,
                   source_observed_at_ms, destination_observed_at_ms,
                   preflight_report_json
               ) VALUES (
                   ?, ?, ?, ?, ?, 'PreflightPassed', 'shared_storage_memory', 'core',
                   ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '{}'
               )"#,
        )
        .bind(migration_id)
        .bind(&operation_id)
        .bind(vm_id)
        .bind(source_node_id)
        .bind(destination_node_id)
        .bind(SRC_VER)
        .bind(DST_VER)
        .bind(PLACEMENT_GEN)
        .bind(HANDOFF_EPOCH)
        .bind(format!("src-{migration_id}"))
        .bind(format!("dst-{migration_id}"))
        .bind(format!("cancel-src-{migration_id}"))
        .bind(format!("cancel-dst-{migration_id}"))
        .bind(now_ms)
        .bind(now_ms)
        .execute(pool)
        .await
        .expect("seed core migration");
        operation_id
    }

    fn plan_input(
        plan_id: &str,
        node_id: &str,
        target: Option<&str>,
        operation_id: &str,
    ) -> CreateNodeRehomePlanInput {
        CreateNodeRehomePlanInput {
            plan_id: plan_id.to_string(),
            node_id: node_id.to_string(),
            target_node_id: target.map(str::to_string),
            allow_workload_stop: false,
            requested_by: Some("op-user".to_string()),
            reason: Some("explicit drain".to_string()),
            operation_id: Some(operation_id.to_string()),
        }
    }

    async fn create_plan_with_vms(
        repo: &NodeRehomeRepository,
        pool: &StorePool,
        plan_id: &str,
        vms: &[&str],
    ) -> NodeRehomePlanRow {
        seed_node(pool, SRC).await;
        seed_node(pool, DST).await;
        let out = repo
            .create_or_reuse_plan(
                &plan_input(plan_id, SRC, Some(DST), &format!("op-{plan_id}")),
                None,
            )
            .await
            .expect("create plan");
        for vm in vms {
            seed_vm(pool, vm, SRC).await;
            repo.add_entry(
                &AddNodeRehomePlanEntryInput {
                    plan_id: plan_id.to_string(),
                    vm_id: (*vm).to_string(),
                    requested_by: Some("op-user".to_string()),
                },
                None,
            )
            .await
            .expect("add entry");
        }
        out.plan
    }

    fn bind_input(
        plan_id: &str,
        vm_id: &str,
        entry_generation: i64,
        migration_id: &str,
        operation_id: &str,
    ) -> BindNodeRehomeMigrationInput {
        BindNodeRehomeMigrationInput {
            plan_id: plan_id.to_string(),
            vm_id: vm_id.to_string(),
            expected_generation: entry_generation,
            destination_node_id: DST.to_string(),
            migration_id: migration_id.to_string(),
            operation_id: operation_id.to_string(),
            placement_generation: PLACEMENT_GEN,
            source_expected_vm_version: SRC_VER,
            destination_expected_vm_version: DST_VER,
            handoff_epoch: HANDOFF_EPOCH,
            preflight_report_json: Some("{\"ok\":true}".to_string()),
            actor: Some("rehomer".to_string()),
        }
    }

    fn test_audit(outbox_id: &str) -> AuditOutboxInsert {
        AuditOutboxInsert {
            outbox_id: outbox_id.to_string(),
            audit_id: format!("audit-{outbox_id}"),
            created_at_ms: chv_common::now_unix_ms(),
            payload: AuditLogInsert {
                occurred_at_ms: chv_common::now_unix_ms(),
                actor_id: "user-op".to_string(),
                actor_username: "op".to_string(),
                actor_role: "operator".to_string(),
                action: "drain_node".to_string(),
                method: "POST".to_string(),
                path: "/nodes/drain".to_string(),
                resource_kind: Some("node".to_string()),
                resource_id: Some(SRC.to_string()),
                outcome: "success".to_string(),
                status_code: 200,
                correlation_id: None,
                operation_id: Some("op-audit".to_string()),
                source_ip: None,
                metadata: "{}".to_string(),
            },
        }
    }

    #[tokio::test]
    async fn migration_0109_is_pinned_additive_and_schema_objects_exist() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let migration_path =
            manifest_dir.join("../../cmd/chv-controlplane/migrations/0109_node_rehome_plans.sql");
        let bytes = std::fs::read(&migration_path).expect("read 0109 migration");
        let digest = hex::encode(Sha256::digest(&bytes));
        let fixture = std::fs::read_to_string(
            manifest_dir.join("../../tests/fixtures/immutable-migrations.sha256"),
        )
        .expect("read immutable pin fixture");
        let expected =
            format!("{digest}  cmd/chv-controlplane/migrations/0109_node_rehome_plans.sql");
        assert!(
            fixture.lines().any(|line| line == expected),
            "0109 migration must be pinned exactly: {expected}"
        );

        let db = TestDb::new().await;
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' \
             AND name IN ('node_rehome_plans', 'node_rehome_plan_entries') ORDER BY name",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(
            tables,
            vec!["node_rehome_plan_entries", "node_rehome_plans"]
        );
        let objects: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN (\
             'node_rehome_plans_one_unresolved_node_idx',\
             'node_rehome_plan_entries_one_in_flight_idx',\
             'trg_node_rehome_plans_identity_immutable',\
             'trg_node_rehome_plan_entries_binding_immutable')",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(objects, 4, "0109 indexes/triggers must all exist");

        // A legacy migration row keeps its default lane/nullable Core fences.
        seed_node(&db.pool, SRC).await;
        seed_node(&db.pool, DST).await;
        seed_vm(&db.pool, "vm-legacy", SRC).await;
        sqlx::query(
            "INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, \
             operation_type, status) VALUES ('op-legacy', 'idem-legacy', 'vm', 'vm-legacy', 'Migrate', 'Running')",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO migrations (migration_id, operation_id, vm_id, source_node_id, \
             destination_node_id, phase) VALUES ('mig-legacy', 'op-legacy', 'vm-legacy', ?, ?, 'Prepared')",
        )
        .bind(SRC)
        .bind(DST)
        .execute(&db.pool)
        .await
        .unwrap();
        let legacy: (String, Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT migration_lane, source_expected_vm_version, \
                 destination_expected_vm_version, core_placement_generation, core_handoff_epoch \
                 FROM migrations WHERE migration_id = 'mig-legacy'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(legacy, ("legacy".to_string(), None, None, None, None));
    }

    #[tokio::test]
    async fn create_plan_is_idempotent_and_refuses_conflicting_requests() {
        let db = TestDb::new().await;
        seed_node(&db.pool, SRC).await;
        seed_node(&db.pool, DST).await;
        let repo = NodeRehomeRepository::new(db.pool.clone());

        let audit = test_audit("rehome-plan-create");
        let first = repo
            .create_or_reuse_plan(&plan_input("plan-1", SRC, Some(DST), "op-1"), Some(&audit))
            .await
            .unwrap();
        assert!(!first.reused);
        assert_eq!(first.plan.state, "Active");
        assert_eq!(first.plan.generation, 1);
        assert_eq!(first.plan.target_node_id.as_deref(), Some(DST));
        let outbox_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_outbox WHERE outbox_id = 'rehome-plan-create'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(outbox_count, 1);

        let replay = repo
            .create_or_reuse_plan(&plan_input("plan-1", SRC, Some(DST), "op-1"), None)
            .await
            .unwrap();
        assert!(replay.reused);
        assert_eq!(replay.plan, first.plan, "replay must not mutate the plan");

        let conflict_target = repo
            .create_or_reuse_plan(&plan_input("plan-1", SRC, None, "op-1"), None)
            .await
            .unwrap_err();
        assert!(matches!(conflict_target, StoreError::Conflict { .. }));

        let mut conflict_allow = plan_input("plan-1", SRC, Some(DST), "op-1");
        conflict_allow.allow_workload_stop = true;
        let err = repo
            .create_or_reuse_plan(&conflict_allow, None)
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Conflict { .. }));

        let conflict_operation = repo
            .create_or_reuse_plan(&plan_input("plan-1", SRC, Some(DST), "op-other"), None)
            .await
            .unwrap_err();
        assert!(matches!(conflict_operation, StoreError::Conflict { .. }));

        let other_plan_same_node = repo
            .create_or_reuse_plan(&plan_input("plan-2", SRC, Some(DST), "op-2"), None)
            .await
            .unwrap_err();
        assert!(matches!(other_plan_same_node, StoreError::Conflict { .. }));

        // Same operation/normalized context replay through a different local id
        // reuses the durable plan rather than creating a second unresolved plan.
        let same_op = repo
            .create_or_reuse_plan(&plan_input("plan-3", SRC, Some(DST), "op-1"), None)
            .await
            .unwrap();
        assert!(same_op.reused);
        assert_eq!(same_op.plan.plan_id, "plan-1");

        let cancelled = repo
            .cancel_plan(
                &CancelNodeRehomePlanInput {
                    plan_id: "plan-1".to_string(),
                    expected_state: NodeRehomePlanState::Active,
                    expected_generation: 1,
                    reason: "operator cancelled".to_string(),
                    actor: Some("op-user".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(cancelled.state, "Cancelled");
        let next = repo
            .create_or_reuse_plan(&plan_input("plan-4", SRC, Some(DST), "op-4"), None)
            .await
            .unwrap();
        assert!(!next.reused);
        assert_eq!(next.plan.plan_id, "plan-4");

        let updated = sqlx::query(
            "UPDATE node_rehome_plans SET target_node_id = NULL WHERE plan_id = 'plan-4'",
        )
        .execute(&db.pool)
        .await;
        assert!(
            updated.is_err(),
            "plan identity trigger must reject mutation"
        );
    }

    #[tokio::test]
    async fn entry_cas_tracks_generation_and_blocks_second_inflight_attempt() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        seed_node(&db.pool, SRC).await;
        seed_node(&db.pool, DST).await;
        repo.create_or_reuse_plan(&plan_input("plan-1", SRC, Some(DST), "op-1"), None)
            .await
            .unwrap();
        for vm in ["vm-a", "vm-b"] {
            seed_vm(&db.pool, vm, SRC).await;
            let add = AddNodeRehomePlanEntryInput {
                plan_id: "plan-1".to_string(),
                vm_id: vm.to_string(),
                requested_by: Some("op-user".to_string()),
            };
            let first = repo.add_entry(&add, None).await.unwrap();
            assert!(!first.reused);
            let second = repo.add_entry(&add, None).await.unwrap();
            assert!(second.reused);
            assert_eq!(second.entry.generation, 1);
        }

        let started = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-1".to_string(),
                    vm_id: "vm-a".to_string(),
                    expected_generation: 1,
                    actor: Some("rehomer".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(started.state, "Preflighting");
        assert_eq!(started.generation, 2);

        let stale = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-1".to_string(),
                    vm_id: "vm-a".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(stale, StoreError::StaleVersion { .. }));

        let second_inflight = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-1".to_string(),
                    vm_id: "vm-b".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(second_inflight, StoreError::Conflict { .. }));

        let operation_id = seed_core_migration(&db.pool, "mig-a", "vm-a", SRC, DST).await;
        let mut bad_bind = bind_input("plan-1", "vm-a", 2, "mig-a", &operation_id);
        bad_bind.placement_generation = PLACEMENT_GEN + 1;
        assert!(matches!(
            repo.bind_entry_migration(&bad_bind, None)
                .await
                .unwrap_err(),
            StoreError::Conflict { .. }
        ));

        let bound = repo
            .bind_entry_migration(
                &bind_input("plan-1", "vm-a", 2, "mig-a", &operation_id),
                None,
            )
            .await
            .unwrap();
        assert_eq!(bound.state, "Migrating");
        assert_eq!(bound.generation, 3);
        assert_eq!(bound.migration_id.as_deref(), Some("mig-a"));
        assert_eq!(bound.operation_id.as_deref(), Some(operation_id.as_str()));
        assert_eq!(bound.destination_node_id.as_deref(), Some(DST));
        assert_eq!(bound.placement_generation, Some(PLACEMENT_GEN));
        assert_eq!(bound.source_expected_vm_version, Some(SRC_VER));
        assert_eq!(bound.destination_expected_vm_version, Some(DST_VER));
        assert_eq!(bound.handoff_epoch, Some(HANDOFF_EPOCH));

        let blocked_attempt = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-1".to_string(),
                    vm_id: "vm-b".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(blocked_attempt, StoreError::Conflict { .. }));

        let bind_immutable = sqlx::query(
            "UPDATE node_rehome_plan_entries SET migration_id = 'other' WHERE plan_id = 'plan-1' AND vm_id = 'vm-a'",
        )
        .execute(&db.pool)
        .await;
        assert!(
            bind_immutable.is_err(),
            "bound entry fences must be immutable"
        );
    }

    #[tokio::test]
    async fn bind_entry_enforces_explicit_target_and_live_destination() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        create_plan_with_vms(&repo, &db.pool, "plan-target", &["vm-target"]).await;
        let started = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-target".to_string(),
                    vm_id: "vm-target".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap();
        seed_node(&db.pool, "node-alt").await;
        let op_alt = seed_core_migration(&db.pool, "mig-alt", "vm-target", SRC, "node-alt").await;

        let mismatch = repo
            .bind_entry_migration(
                &BindNodeRehomeMigrationInput {
                    destination_node_id: "node-alt".to_string(),
                    ..bind_input(
                        "plan-target",
                        "vm-target",
                        started.generation,
                        "mig-alt",
                        &op_alt,
                    )
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(mismatch, StoreError::Conflict { .. }));
        sqlx::query("UPDATE migrations SET phase = 'Failed' WHERE migration_id = 'mig-alt'")
            .execute(&db.pool)
            .await
            .unwrap();

        // Even if the explicit target is removed after the plan was created,
        // binding to it must refuse truthfully rather than writing a dead link.
        sqlx::query(
            "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
             WHERE node_id = ?",
        )
        .bind(DST)
        .execute(&db.pool)
        .await
        .unwrap();
        let op_dst = seed_core_migration(&db.pool, "mig-dst", "vm-target", SRC, DST).await;
        let removed = repo
            .bind_entry_migration(
                &bind_input(
                    "plan-target",
                    "vm-target",
                    started.generation,
                    "mig-dst",
                    &op_dst,
                ),
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(removed, StoreError::Conflict { .. }));
    }

    #[tokio::test]
    async fn preflight_refusal_blocks_entry_and_cancels_cleanly() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        let plan = create_plan_with_vms(&repo, &db.pool, "plan-refuse", &["vm-r"]).await;
        assert_eq!(plan.state, "Active");
        let started = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-refuse".to_string(),
                    vm_id: "vm-r".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap();
        let blocked = repo
            .block_entry(
                &BlockNodeRehomeEntryInput {
                    plan_id: "plan-refuse".to_string(),
                    vm_id: "vm-r".to_string(),
                    expected_generation: started.generation,
                    refusal_code: "MIGRATION_CPU_INCOMPATIBLE".to_string(),
                    refusal_reason: "CPU baseline mismatch".to_string(),
                    actor: Some("rehomer".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(blocked.state, "Blocked");
        assert_eq!(
            blocked.refusal_code.as_deref(),
            Some("MIGRATION_CPU_INCOMPATIBLE")
        );
        assert_eq!(blocked.generation, 3);

        let cancelled = repo
            .cancel_entry(
                &CancelNodeRehomeEntryInput {
                    plan_id: "plan-refuse".to_string(),
                    vm_id: "vm-r".to_string(),
                    expected_generation: blocked.generation,
                    reason: "operator selected cancel".to_string(),
                    actor: Some("op-user".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(cancelled.state, "Cancelled");
        assert_eq!(
            cancelled.cancel_reason.as_deref(),
            Some("operator selected cancel")
        );
    }
    #[tokio::test]
    async fn needs_attention_blocks_all_scheduling_until_explicit_resolution() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        create_plan_with_vms(&repo, &db.pool, "plan-attn", &["vm-a", "vm-b", "vm-c"]).await;

        let started_a = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-attn".to_string(),
                    vm_id: "vm-a".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap();
        let attention = repo
            .mark_entry_needs_attention(
                &MarkNodeRehomeEntryNeedsAttentionInput {
                    plan_id: "plan-attn".to_string(),
                    vm_id: "vm-a".to_string(),
                    expected_entry_generation: started_a.generation,
                    expected_plan_generation: 1,
                    refusal_code: Some("MIGRATION_POST_SEND_AMBIGUOUS".to_string()),
                    refusal_reason: "post-send report ambiguous".to_string(),
                    actor: Some("rehomer".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(attention.entry.state, "NeedsAttention");
        assert_eq!(attention.entry.generation, 3);
        assert_eq!(attention.plan.state, "NeedsAttention");
        assert_eq!(attention.plan.generation, 2);

        let blocked_schedule = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-attn".to_string(),
                    vm_id: "vm-b".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(blocked_schedule, StoreError::Conflict { .. }));

        let resolved_entry = repo
            .resolve_entry_attention(
                &ResolveNodeRehomeEntryAttentionInput {
                    plan_id: "plan-attn".to_string(),
                    vm_id: "vm-a".to_string(),
                    expected_entry_generation: 3,
                    expected_plan_generation: 2,
                    reason: "operator inspected; attempt remains failed".to_string(),
                    actor: Some("operator".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(resolved_entry.entry.state, "Failed");
        assert_eq!(resolved_entry.entry.generation, 4);
        assert_eq!(
            resolved_entry.plan.state, "NeedsAttention",
            "resolving an entry never auto-unblocks the plan"
        );

        let still_blocked = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-attn".to_string(),
                    vm_id: "vm-b".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(still_blocked, StoreError::Conflict { .. }));

        let resolved_plan = repo
            .resolve_plan(
                &ResolveNodeRehomePlanInput {
                    plan_id: "plan-attn".to_string(),
                    expected_state: NodeRehomePlanState::NeedsAttention,
                    expected_generation: 2,
                    reason: "operator resumed after inspection".to_string(),
                    actor: Some("operator".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(resolved_plan.state, "Active");
        assert_eq!(resolved_plan.generation, 3);
        assert_eq!(resolved_plan.refusal_reason, None);
        assert!(resolved_plan.resolved_at.is_some());

        let started_b = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-attn".to_string(),
                    vm_id: "vm-b".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(started_b.state, "Preflighting");
        repo.cancel_entry(
            &CancelNodeRehomeEntryInput {
                plan_id: "plan-attn".to_string(),
                vm_id: "vm-b".to_string(),
                expected_generation: started_b.generation,
                reason: "cancel pre-send".to_string(),
                actor: None,
            },
            None,
        )
        .await
        .unwrap();

        let blocked_plan = repo
            .mark_plan_blocked(
                &MarkNodeRehomePlanBlockedInput {
                    plan_id: "plan-attn".to_string(),
                    expected_state: NodeRehomePlanState::Active,
                    expected_generation: 3,
                    refusal_code: "DRAIN_BLOCKED".to_string(),
                    refusal_reason: "no migratable candidate".to_string(),
                    actor: Some("operator".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(blocked_plan.state, "Blocked");
        assert_eq!(blocked_plan.generation, 4);

        let blocked_c = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-attn".to_string(),
                    vm_id: "vm-c".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(blocked_c, StoreError::Conflict { .. }));

        let resumed = repo
            .resume_plan(
                &ResumeNodeRehomePlanInput {
                    plan_id: "plan-attn".to_string(),
                    expected_state: NodeRehomePlanState::Blocked,
                    expected_generation: 4,
                    reason: "operator corrected destination capacity".to_string(),
                    actor: Some("operator".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(resumed.state, "Active");
        assert_eq!(resumed.generation, 5);
        assert!(resumed.resumed_at.is_some());
        assert_eq!(
            resumed.resume_reason.as_deref(),
            Some("operator corrected destination capacity")
        );

        let started_c = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-attn".to_string(),
                    vm_id: "vm-c".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(started_c.state, "Preflighting");
    }

    #[tokio::test]
    async fn add_entry_replay_refuses_terminal_plan_even_for_existing_entry() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        create_plan_with_vms(&repo, &db.pool, "plan-terminal", &["vm-a"]).await;
        let cancelled = repo
            .cancel_plan(
                &CancelNodeRehomePlanInput {
                    plan_id: "plan-terminal".to_string(),
                    expected_state: NodeRehomePlanState::Active,
                    expected_generation: 1,
                    reason: "operator cancelled drain".to_string(),
                    actor: Some("operator".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(cancelled.state, "Cancelled");

        let replay = repo
            .add_entry(
                &AddNodeRehomePlanEntryInput {
                    plan_id: "plan-terminal".to_string(),
                    vm_id: "vm-a".to_string(),
                    requested_by: Some("op-user".to_string()),
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(replay, StoreError::Conflict { .. }),
            "existing entry replay must not bypass terminal-plan refusal: {replay:?}"
        );

        seed_vm(&db.pool, "vm-new", SRC).await;
        let new_entry = repo
            .add_entry(
                &AddNodeRehomePlanEntryInput {
                    plan_id: "plan-terminal".to_string(),
                    vm_id: "vm-new".to_string(),
                    requested_by: Some("op-user".to_string()),
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(new_entry, StoreError::Conflict { .. }));
    }

    #[tokio::test]
    async fn bounded_status_queries_count_limit_and_summarize_truthfully() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        create_plan_with_vms(&repo, &db.pool, "plan-bounded", &["vm-a", "vm-b", "vm-c"]).await;

        assert_eq!(repo.count_plans_for_node(SRC).await.unwrap(), 1);
        assert!(repo
            .list_plans_for_node_limited(SRC, 0)
            .await
            .unwrap()
            .is_empty());
        let limited_plans = repo.list_plans_for_node_limited(SRC, 1).await.unwrap();
        assert_eq!(limited_plans.len(), 1);
        assert_eq!(limited_plans[0].plan_id, "plan-bounded");

        assert_eq!(
            repo.count_entries_for_plan("plan-bounded").await.unwrap(),
            3
        );
        let limited_entries = repo
            .list_entries_for_plan_limited("plan-bounded", 2)
            .await
            .unwrap();
        assert_eq!(limited_entries.len(), 2);
        assert!(repo
            .list_entries_for_plan_limited("plan-bounded", 0)
            .await
            .unwrap()
            .is_empty());

        let summary = repo.inspect_node_summary(SRC).await.unwrap();
        assert_eq!(
            summary
                .unresolved_plan
                .as_ref()
                .map(|plan| plan.plan_id.as_str()),
            Some("plan-bounded")
        );
        assert_eq!(summary.blocked_entry_count, 0);
        assert_eq!(summary.needs_attention_entry_count, 0);
        assert_eq!(summary.in_flight_entry_count, 0);
        assert_eq!(summary.non_terminal_migration_count, 0);
        assert!(summary.blocks_maintenance_entry());

        let started = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-bounded".to_string(),
                    vm_id: "vm-a".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap();
        let summary = repo.inspect_node_summary(SRC).await.unwrap();
        assert_eq!(summary.in_flight_entry_count, 1);
        assert_eq!(summary.blocked_entry_count, 0);

        repo.block_entry(
            &BlockNodeRehomeEntryInput {
                plan_id: "plan-bounded".to_string(),
                vm_id: "vm-a".to_string(),
                expected_generation: started.generation,
                refusal_code: "MIGRATION_DEST_CAPACITY".to_string(),
                refusal_reason: "destination lacks capacity".to_string(),
                actor: None,
            },
            None,
        )
        .await
        .unwrap();
        let summary = repo.inspect_node_summary(SRC).await.unwrap();
        assert_eq!(summary.in_flight_entry_count, 0);
        assert_eq!(summary.blocked_entry_count, 1);
        assert!(summary.blocks_maintenance_entry());
    }

    #[tokio::test]
    async fn cancel_plan_cancels_presend_entries_and_preserves_migrating_attention() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        create_plan_with_vms(&repo, &db.pool, "plan-cancel", &["vm-pending", "vm-moving"]).await;

        let started = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-cancel".to_string(),
                    vm_id: "vm-moving".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap();
        let operation_id = seed_core_migration(&db.pool, "mig-moving", "vm-moving", SRC, DST).await;
        let bound = repo
            .bind_entry_migration(
                &bind_input(
                    "plan-cancel",
                    "vm-moving",
                    started.generation,
                    "mig-moving",
                    &operation_id,
                ),
                None,
            )
            .await
            .unwrap();
        assert_eq!(bound.state, "Migrating");

        let cancelled = repo
            .cancel_plan(
                &CancelNodeRehomePlanInput {
                    plan_id: "plan-cancel".to_string(),
                    expected_state: NodeRehomePlanState::Active,
                    expected_generation: 1,
                    reason: "operator cancelled drain".to_string(),
                    actor: Some("operator".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(cancelled.state, "Cancelled");
        assert_eq!(cancelled.generation, 2);
        assert_eq!(
            cancelled.cancel_reason.as_deref(),
            Some("operator cancelled drain")
        );
        assert!(cancelled.cancelled_at.is_some());

        let pending = repo
            .get_entry("plan-cancel", "vm-pending")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pending.state, "Cancelled");
        assert_eq!(pending.generation, 2);
        let moving = repo
            .get_entry("plan-cancel", "vm-moving")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            moving.state, "Migrating",
            "cancel plan must not fabricate a migration outcome"
        );
        assert_eq!(moving.generation, bound.generation);

        sqlx::query(
            "UPDATE migrations SET phase = 'NeedsAttention', send_invoked_at = \
             strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), error_message = 'ambiguous post-send' \
             WHERE migration_id = 'mig-moving'",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let converged = repo
            .converge_entry_from_migration(
                &ConvergeNodeRehomeEntryInput {
                    plan_id: "plan-cancel".to_string(),
                    vm_id: "vm-moving".to_string(),
                    expected_entry_generation: moving.generation,
                    expected_plan_generation: cancelled.generation,
                    actor: Some("reaper".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(converged.entry.state, "NeedsAttention");
        assert!(converged.mutated);
        assert_eq!(
            converged.plan.state, "Cancelled",
            "terminal cancelled plan must not be resurrected by entry convergence"
        );
        assert_eq!(converged.plan.generation, 2);
    }

    #[tokio::test]
    async fn convergence_derives_rollback_attention_and_completed_proofs() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        create_plan_with_vms(
            &repo,
            &db.pool,
            "plan-conv",
            &["vm-rollback", "vm-attention"],
        )
        .await;

        // Pre-send failure -> RolledBack, plan remains Active.
        let started = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-conv".to_string(),
                    vm_id: "vm-rollback".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap();
        let op_roll = seed_core_migration(&db.pool, "mig-rollback", "vm-rollback", SRC, DST).await;
        let bound = repo
            .bind_entry_migration(
                &bind_input(
                    "plan-conv",
                    "vm-rollback",
                    started.generation,
                    "mig-rollback",
                    &op_roll,
                ),
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "UPDATE migrations SET phase = 'Failed', error_message = 'pre-send source failure' \
             WHERE migration_id = 'mig-rollback'",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let rolled = repo
            .converge_entry_from_migration(
                &ConvergeNodeRehomeEntryInput {
                    plan_id: "plan-conv".to_string(),
                    vm_id: "vm-rollback".to_string(),
                    expected_entry_generation: bound.generation,
                    expected_plan_generation: 1,
                    actor: Some("reaper".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(rolled.derived_state, NodeRehomeEntryState::RolledBack);
        assert_eq!(rolled.entry.state, "RolledBack");
        assert_eq!(rolled.plan.state, "Active");
        assert!(rolled.mutated);

        // Post-send failure -> NeedsAttention, atomically park plan.
        let started2 = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-conv".to_string(),
                    vm_id: "vm-attention".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap();
        let op_attn =
            seed_core_migration(&db.pool, "mig-attention", "vm-attention", SRC, DST).await;
        let bound2 = repo
            .bind_entry_migration(
                &bind_input(
                    "plan-conv",
                    "vm-attention",
                    started2.generation,
                    "mig-attention",
                    &op_attn,
                ),
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "UPDATE migrations SET phase = 'Failed', send_invoked_at = \
             strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), error_message = 'post-send unknown' \
             WHERE migration_id = 'mig-attention'",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let attention = repo
            .converge_entry_from_migration(
                &ConvergeNodeRehomeEntryInput {
                    plan_id: "plan-conv".to_string(),
                    vm_id: "vm-attention".to_string(),
                    expected_entry_generation: bound2.generation,
                    expected_plan_generation: 1,
                    actor: Some("reaper".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(attention.entry.state, "NeedsAttention");
        assert_eq!(attention.plan.state, "NeedsAttention");
        assert_eq!(attention.plan.generation, 2);
        assert!(attention.mutated);

        let noop = repo
            .converge_entry_from_migration(
                &ConvergeNodeRehomeEntryInput {
                    plan_id: "plan-conv".to_string(),
                    vm_id: "vm-attention".to_string(),
                    expected_entry_generation: attention.entry.generation,
                    expected_plan_generation: attention.plan.generation,
                    actor: Some("reaper".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert!(!noop.mutated);
        assert_eq!(noop.entry.state, "NeedsAttention");
    }

    #[tokio::test]
    async fn completed_entry_and_plan_require_durable_fresh_proofs() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        create_plan_with_vms(&repo, &db.pool, "plan-done", &["vm-done"]).await;
        let started = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-done".to_string(),
                    vm_id: "vm-done".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap();
        let op_done = seed_core_migration(&db.pool, "mig-done", "vm-done", SRC, DST).await;
        let bound = repo
            .bind_entry_migration(
                &bind_input(
                    "plan-done",
                    "vm-done",
                    started.generation,
                    "mig-done",
                    &op_done,
                ),
                None,
            )
            .await
            .unwrap();

        // Completed migration without all durable proofs must not complete entry.
        sqlx::query("UPDATE migrations SET phase = 'Completed' WHERE migration_id = 'mig-done'")
            .execute(&db.pool)
            .await
            .unwrap();
        let attention = repo
            .converge_entry_from_migration(
                &ConvergeNodeRehomeEntryInput {
                    plan_id: "plan-done".to_string(),
                    vm_id: "vm-done".to_string(),
                    expected_entry_generation: bound.generation,
                    expected_plan_generation: 1,
                    actor: Some("reaper".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(attention.entry.state, "NeedsAttention");
        assert_eq!(
            attention.entry.refusal_code.as_deref(),
            Some("MIGRATION_COMPLETION_PROOF_MISSING")
        );
        assert_eq!(attention.plan.state, "NeedsAttention");

        // Once all proof markers exist, deterministic convergence yields Completed
        // but still leaves plan resolution to the operator.
        sqlx::query(
            "UPDATE migrations SET destination_receiver_ready_at = \
             strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), \
             destination_activation_observed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), \
             destination_promoted_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
             WHERE migration_id = 'mig-done'",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let completed_entry = repo
            .converge_entry_from_migration(
                &ConvergeNodeRehomeEntryInput {
                    plan_id: "plan-done".to_string(),
                    vm_id: "vm-done".to_string(),
                    expected_entry_generation: attention.entry.generation,
                    expected_plan_generation: attention.plan.generation,
                    actor: Some("reaper".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(completed_entry.entry.state, "Completed");
        assert!(completed_entry.entry.completed_at.is_some());
        assert_eq!(completed_entry.entry.refusal_code, None);
        assert_eq!(completed_entry.entry.refusal_reason, None);
        assert_eq!(completed_entry.plan.state, "NeedsAttention");

        let resolved = repo
            .resolve_plan(
                &ResolveNodeRehomePlanInput {
                    plan_id: "plan-done".to_string(),
                    expected_state: NodeRehomePlanState::NeedsAttention,
                    expected_generation: completed_entry.plan.generation,
                    reason: "operator inspected proof".to_string(),
                    actor: Some("operator".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(resolved.state, "Active");

        let now_ms = chv_common::now_unix_ms();
        let stale_proof = CompleteNodeRehomePlanInput {
            plan_id: "plan-done".to_string(),
            expected_state: NodeRehomePlanState::Active,
            expected_generation: resolved.generation,
            proof: NodeEmptyProofInput {
                observed_at_ms: now_ms - NODE_REHOME_PROOF_MAX_AGE_MS - 1_000,
                evidence_json: "{\"probe\":\"workloads\"}".to_string(),
            },
            actor: Some("operator".to_string()),
        };
        assert!(matches!(
            repo.complete_plan(&stale_proof, None).await.unwrap_err(),
            StoreError::InvalidConfiguration { .. }
        ));
        let future_proof = CompleteNodeRehomePlanInput {
            proof: NodeEmptyProofInput {
                observed_at_ms: now_ms + NODE_REHOME_PROOF_FUTURE_SKEW_MS + 5_000,
                evidence_json: "{\"probe\":\"workloads\"}".to_string(),
            },
            ..stale_proof
        };
        assert!(matches!(
            repo.complete_plan(&future_proof, None).await.unwrap_err(),
            StoreError::InvalidConfiguration { .. }
        ));
        let plan_still_active = repo.get_plan("plan-done").await.unwrap().unwrap();
        assert_eq!(plan_still_active.state, "Active");
        assert_eq!(plan_still_active.generation, resolved.generation);

        let completed_plan = repo
            .complete_plan(
                &CompleteNodeRehomePlanInput {
                    plan_id: "plan-done".to_string(),
                    expected_state: NodeRehomePlanState::Active,
                    expected_generation: resolved.generation,
                    proof: NodeEmptyProofInput {
                        observed_at_ms: now_ms,
                        evidence_json: "{\"probe\":\"workloads\",\"remaining\":[]}".to_string(),
                    },
                    actor: Some("operator".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(completed_plan.state, "Completed");
        assert_eq!(completed_plan.generation, resolved.generation + 1);
        assert!(completed_plan.completed_at.is_some());
        assert_eq!(completed_plan.node_empty_proof_observed_at_ms, Some(now_ms));
        assert!(completed_plan.node_empty_proof_recorded_at.is_some());
        assert_eq!(
            completed_plan.node_empty_proof_fresh_until_ms,
            Some(now_ms + NODE_REHOME_PROOF_MAX_AGE_MS)
        );
        assert_eq!(
            completed_plan.node_empty_proof_evidence_json.as_deref(),
            Some("{\"probe\":\"workloads\",\"remaining\":[]}")
        );

        let node_state: String =
            sqlx::query_scalar("SELECT desired_state FROM node_desired_state WHERE node_id = ?")
                .bind(SRC)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(
            node_state, "Draining",
            "store never auto-enters Maintenance/Cordoned"
        );
    }

    #[tokio::test]
    async fn complete_plan_refuses_unsettled_entries() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        create_plan_with_vms(&repo, &db.pool, "plan-unsettled", &["vm-blocked"]).await;
        let started = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-unsettled".to_string(),
                    vm_id: "vm-blocked".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap();
        repo.block_entry(
            &BlockNodeRehomeEntryInput {
                plan_id: "plan-unsettled".to_string(),
                vm_id: "vm-blocked".to_string(),
                expected_generation: started.generation,
                refusal_code: "MIGRATION_NETWORK_UNISOLATED".to_string(),
                refusal_reason: "network unisolated".to_string(),
                actor: None,
            },
            None,
        )
        .await
        .unwrap();
        let proof = NodeEmptyProofInput {
            observed_at_ms: chv_common::now_unix_ms(),
            evidence_json: "{\"probe\":\"workloads\",\"remaining\":[]}".to_string(),
        };
        let refused = repo
            .complete_plan(
                &CompleteNodeRehomePlanInput {
                    plan_id: "plan-unsettled".to_string(),
                    expected_state: NodeRehomePlanState::Active,
                    expected_generation: 1,
                    proof: proof.clone(),
                    actor: None,
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(refused, StoreError::Conflict { .. }));
    }

    #[tokio::test]
    async fn queries_audit_lists_and_activity_reflect_truthful_state() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        create_plan_with_vms(&repo, &db.pool, "plan-q", &["vm-q"]).await;

        assert_eq!(
            repo.get_plan("plan-q").await.unwrap().unwrap().plan_id,
            "plan-q"
        );
        assert_eq!(
            repo.get_entry("plan-q", "vm-q")
                .await
                .unwrap()
                .unwrap()
                .vm_id,
            "vm-q"
        );
        assert_eq!(
            repo.find_unresolved_plan_for_node(SRC)
                .await
                .unwrap()
                .unwrap()
                .plan_id,
            "plan-q"
        );
        assert_eq!(repo.list_plans_for_node(SRC).await.unwrap().len(), 1);
        assert_eq!(repo.list_unresolved_plans().await.unwrap().len(), 1);
        assert_eq!(repo.list_entries_for_plan("plan-q").await.unwrap().len(), 1);
        assert_eq!(repo.list_entries_for_vm("vm-q").await.unwrap().len(), 1);
        assert!(repo
            .list_entries_needing_attention()
            .await
            .unwrap()
            .is_empty());

        let started = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-q".to_string(),
                    vm_id: "vm-q".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap();
        let candidates = repo.list_convergence_candidates(10).await.unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].vm_id, "vm-q");
        assert_eq!(candidates[0].entry_state, "Preflighting");
        assert_eq!(candidates[0].entry_generation, started.generation);
        let activity = repo.inspect_node_activity(SRC).await.unwrap();
        assert!(activity.blocks_maintenance_entry());
        assert_eq!(activity.in_flight_entries.len(), 1);
        assert_eq!(activity.unresolved_plan.as_ref().unwrap().plan_id, "plan-q");

        let op_id = seed_core_migration(&db.pool, "mig-q", "vm-q", SRC, DST).await;
        let activity = repo.inspect_node_activity(SRC).await.unwrap();
        assert_eq!(activity.non_terminal_migration_ids, vec!["mig-q"]);
        let _ = op_id;

        repo.cancel_plan(
            &CancelNodeRehomePlanInput {
                plan_id: "plan-q".to_string(),
                expected_state: NodeRehomePlanState::Active,
                expected_generation: 1,
                reason: "operator cancelled".to_string(),
                actor: None,
            },
            None,
        )
        .await
        .unwrap();
        let cancelled_entry = repo.get_entry("plan-q", "vm-q").await.unwrap().unwrap();
        assert_eq!(cancelled_entry.state, "Cancelled");
        let activity = repo.inspect_node_activity(SRC).await.unwrap();
        assert!(activity.unresolved_plan.is_none());
        assert!(
            activity.blocks_maintenance_entry(),
            "non-terminal migration still blocks maintenance"
        );
        sqlx::query("UPDATE migrations SET phase = 'Completed' WHERE migration_id = 'mig-q'")
            .execute(&db.pool)
            .await
            .unwrap();
        let activity = repo.inspect_node_activity(SRC).await.unwrap();
        assert!(!activity.blocks_maintenance_entry());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_preflight_claims_serialize_to_one_in_flight() {
        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!(
            "sqlite://{}",
            dir.path().join("rehome-concurrent.db").display()
        );
        let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
            .expect("sqlite options")
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            .busy_timeout(std::time::Duration::from_secs(5));
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(4)
            .acquire_timeout(std::time::Duration::from_secs(5))
            .connect_with(options)
            .await
            .expect("pool");
        crate::run_migrations(&pool, None)
            .await
            .expect("migrations");
        let repo = NodeRehomeRepository::new(pool.clone());
        seed_node(&pool, SRC).await;
        seed_node(&pool, DST).await;
        repo.create_or_reuse_plan(&plan_input("plan-conc", SRC, Some(DST), "op-conc"), None)
            .await
            .unwrap();
        for vm in ["vm-c1", "vm-c2"] {
            seed_vm(&pool, vm, SRC).await;
            repo.add_entry(
                &AddNodeRehomePlanEntryInput {
                    plan_id: "plan-conc".to_string(),
                    vm_id: vm.to_string(),
                    requested_by: None,
                },
                None,
            )
            .await
            .unwrap();
        }
        let task = |vm: &'static str| {
            let repo = repo.clone();
            tokio::spawn(async move {
                repo.start_entry_preflight(
                    &StartNodeRehomeEntryPreflightInput {
                        plan_id: "plan-conc".to_string(),
                        vm_id: vm.to_string(),
                        expected_generation: 1,
                        actor: None,
                    },
                    None,
                )
                .await
            })
        };
        let (r1, r2) = tokio::join!(task("vm-c1"), task("vm-c2"));
        let r1 = r1.unwrap();
        let r2 = r2.unwrap();
        let successes = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
        let conflicts = usize::from(matches!(r1, Err(StoreError::Conflict { .. })))
            + usize::from(matches!(r2, Err(StoreError::Conflict { .. })));
        assert_eq!(
            successes, 1,
            "exactly one concurrent claim may succeed: {r1:?} {r2:?}"
        );
        assert_eq!(
            conflicts, 1,
            "the losing claim must be a typed Conflict: {r1:?} {r2:?}"
        );

        let direct = sqlx::query(
            "UPDATE node_rehome_plan_entries SET state = 'Preflighting' \
             WHERE plan_id = 'plan-conc' AND state = 'Pending'",
        )
        .execute(&pool)
        .await;
        assert!(
            direct.is_err(),
            "partial unique index must reject a second in-flight entry even outside the repository"
        );
    }

    #[tokio::test]
    async fn explicit_plan_needs_attention_is_cas_guarded_and_blocks_scheduling() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        create_plan_with_vms(&repo, &db.pool, "plan-direct-attn", &["vm-d"]).await;

        let stale = repo
            .mark_plan_needs_attention(
                &MarkNodeRehomePlanNeedsAttentionInput {
                    plan_id: "plan-direct-attn".to_string(),
                    expected_state: NodeRehomePlanState::Active,
                    expected_generation: 99,
                    refusal_code: Some("DRAIN_BLOCKED".to_string()),
                    refusal_reason: "wrong generation".to_string(),
                    actor: Some("operator".to_string()),
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(stale, StoreError::StaleVersion { .. }));

        let attention = repo
            .mark_plan_needs_attention(
                &MarkNodeRehomePlanNeedsAttentionInput {
                    plan_id: "plan-direct-attn".to_string(),
                    expected_state: NodeRehomePlanState::Active,
                    expected_generation: 1,
                    refusal_code: Some("DRAIN_BLOCKED".to_string()),
                    refusal_reason: "operator inspection required".to_string(),
                    actor: Some("operator".to_string()),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(attention.state, "NeedsAttention");
        assert_eq!(attention.generation, 2);
        assert_eq!(attention.refusal_code.as_deref(), Some("DRAIN_BLOCKED"));
        assert_eq!(
            attention.error_message.as_deref(),
            Some("operator inspection required")
        );

        let refused = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: "plan-direct-attn".to_string(),
                    vm_id: "vm-d".to_string(),
                    expected_generation: 1,
                    actor: None,
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(refused, StoreError::Conflict { .. }));
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_entry_direct(
        conn: &mut sqlx::SqliteConnection,
        plan_id: &str,
        source_node_id: &str,
        vm_id: &str,
        state: &str,
        updated_at: &str,
        destination_node_id: Option<&str>,
        migration_id: Option<&str>,
    ) {
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
            .bind(vm_id)
            .bind(source_node_id)
            .bind(vm_id)
            .execute(&mut *conn)
            .await
            .expect("seed direct vm");
        let migrating = state == "Migrating";
        let operation_id = migration_id.map(|id| format!("op-{id}"));
        let placement_generation = migrating.then_some(PLACEMENT_GEN);
        let source_version = migrating.then_some(SRC_VER);
        let destination_version = migrating.then_some(DST_VER);
        let handoff_epoch = migrating.then_some(HANDOFF_EPOCH);
        let refusal_code = (state == "Blocked").then_some("TEST_BLOCKED");
        let refusal_reason = match state {
            "Blocked" | "NeedsAttention" => Some("direct test refusal"),
            _ => None,
        };
        let error_message = (state == "NeedsAttention").then_some("direct test attention");
        sqlx::query(
            r#"INSERT INTO node_rehome_plan_entries (
                   plan_id, vm_id, state, destination_node_id, migration_id,
                   operation_id, placement_generation, source_expected_vm_version,
                   destination_expected_vm_version, handoff_epoch, refusal_code,
                   refusal_reason, error_message, created_at, updated_at, generation
               ) VALUES (
                   ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1
               )"#,
        )
        .bind(plan_id)
        .bind(vm_id)
        .bind(state)
        .bind(destination_node_id)
        .bind(migration_id)
        .bind(operation_id)
        .bind(placement_generation)
        .bind(source_version)
        .bind(destination_version)
        .bind(handoff_epoch)
        .bind(refusal_code)
        .bind(refusal_reason)
        .bind(error_message)
        .bind(updated_at)
        .bind(updated_at)
        .execute(&mut *conn)
        .await
        .expect("seed direct rehome entry");
    }

    #[tokio::test]
    async fn actionable_convergence_pages_are_not_starved_by_large_pending_blocked_backlog() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        seed_node(&db.pool, SRC).await;
        seed_node(&db.pool, DST).await;
        for node in ["node-preflight", "node-migrating", "node-attention"] {
            seed_node(&db.pool, node).await;
        }
        repo.create_or_reuse_plan(
            &plan_input("plan-backlog", SRC, Some(DST), "op-backlog"),
            None,
        )
        .await
        .unwrap();
        for (plan_id, node_id) in [
            ("plan-preflight", "node-preflight"),
            ("plan-migrating", "node-migrating"),
            ("plan-attention", "node-attention"),
        ] {
            repo.create_or_reuse_plan(
                &plan_input(plan_id, node_id, Some(DST), &format!("op-{plan_id}")),
                None,
            )
            .await
            .unwrap();
        }

        let old = "2020-01-01T00:00:00Z";
        let actionable_at = "2024-01-01T00:00:00Z";
        let mut tx = db.pool.begin().await.expect("begin seed transaction");
        for index in 0..501 {
            insert_entry_direct(
                &mut tx,
                "plan-backlog",
                SRC,
                &format!("vm-pending-{index:04}"),
                "Pending",
                old,
                None,
                None,
            )
            .await;
        }
        for index in 0..501 {
            insert_entry_direct(
                &mut tx,
                "plan-backlog",
                SRC,
                &format!("vm-blocked-{index:04}"),
                "Blocked",
                old,
                None,
                None,
            )
            .await;
        }
        insert_entry_direct(
            &mut tx,
            "plan-preflight",
            "node-preflight",
            "vm-preflight",
            "Preflighting",
            actionable_at,
            Some(DST),
            None,
        )
        .await;
        insert_entry_direct(
            &mut tx,
            "plan-migrating",
            "node-migrating",
            "vm-migrating",
            "Migrating",
            actionable_at,
            Some(DST),
            Some("mig-direct-migrating"),
        )
        .await;
        insert_entry_direct(
            &mut tx,
            "plan-attention",
            "node-attention",
            "vm-attention",
            "NeedsAttention",
            actionable_at,
            Some(DST),
            None,
        )
        .await;
        tx.commit().await.expect("commit seed transaction");

        // Legacy unbounded projection with a small limit is still dominated by
        // the oldest waiting backlog.
        let legacy = repo.list_convergence_candidates(10).await.unwrap();
        assert_eq!(legacy.len(), 10);
        assert!(legacy
            .iter()
            .all(|row| matches!(row.entry_state.as_str(), "Pending" | "Blocked")));

        // Actionable-only pagination never sees the waiting backlog even with
        // >500 Pending and >500 Blocked rows sorted ahead of actionable work.
        let page = repo
            .list_actionable_convergence_candidates_page(None, 10)
            .await
            .unwrap();
        assert_eq!(page.len(), 3, "all actionable states must be reachable");
        let states: Vec<&str> = page.iter().map(|row| row.entry_state.as_str()).collect();
        assert_eq!(states, vec!["NeedsAttention", "Migrating", "Preflighting"]);
        assert!(page.iter().all(|row| row.plan_id != "plan-backlog"));

        // Each actionable row is paginated exactly once using the composite
        // cursor even when timestamps tie.
        let mut seen = Vec::new();
        let mut cursor: Option<NodeRehomeConvergenceCursor> = None;
        loop {
            let batch = repo
                .list_actionable_convergence_candidates_page(cursor.as_ref(), 1)
                .await
                .unwrap();
            let Some(last) = batch.last() else {
                break;
            };
            let next_cursor = NodeRehomeConvergenceCursor {
                entry_updated_at: last.entry_updated_at.clone(),
                plan_id: last.plan_id.clone(),
                vm_id: last.vm_id.clone(),
            };
            seen.extend(batch.into_iter().map(|row| row.vm_id));
            cursor = Some(next_cursor);
        }
        assert_eq!(seen, vec!["vm-attention", "vm-migrating", "vm-preflight"]);
    }

    #[tokio::test]
    async fn bounded_plan_entry_and_binding_queries_keep_stable_cursors() {
        let db = TestDb::new().await;
        let repo = NodeRehomeRepository::new(db.pool.clone());
        for node in [SRC, DST, "node-b", "node-c"] {
            seed_node(&db.pool, node).await;
        }
        for (plan_id, node_id) in [("plan-1", SRC), ("plan-2", "node-b"), ("plan-3", "node-c")] {
            repo.create_or_reuse_plan(
                &plan_input(plan_id, node_id, Some(DST), &format!("op-{plan_id}")),
                None,
            )
            .await
            .unwrap();
        }
        let timestamp = "2024-02-03T04:05:06Z";
        let mut tx = db.pool.begin().await.expect("begin seed transaction");
        for index in 0..5 {
            insert_entry_direct(
                &mut tx,
                "plan-1",
                SRC,
                &format!("vm-entry-{index}"),
                "Pending",
                timestamp,
                None,
                None,
            )
            .await;
        }
        for (plan_id, node_id, vm_id, state, migration_id) in [
            ("plan-1", SRC, "vm-attn-1", "NeedsAttention", None),
            (
                "plan-2",
                "node-b",
                "vm-attn-2",
                "Migrating",
                Some("mig-bind-shared"),
            ),
            ("plan-3", "node-c", "vm-attn-3", "NeedsAttention", None),
        ] {
            insert_entry_direct(
                &mut tx,
                plan_id,
                node_id,
                vm_id,
                state,
                timestamp,
                Some(DST),
                migration_id,
            )
            .await;
        }
        tx.commit().await.expect("commit seed transaction");

        assert!(matches!(
            repo.list_unresolved_plans_page(None, 0).await,
            Err(StoreError::InvalidConfiguration { .. })
        ));
        assert!(matches!(
            repo.list_entries_for_plan_page("plan-1", None, 1001).await,
            Err(StoreError::InvalidConfiguration { .. })
        ));

        let all_plans: Vec<String> = repo
            .list_unresolved_plans()
            .await
            .unwrap()
            .into_iter()
            .map(|plan| plan.plan_id)
            .collect();
        let mut paged_plans = Vec::new();
        let mut plan_cursor: Option<NodeRehomePlanListCursor> = None;
        loop {
            let page = repo
                .list_unresolved_plans_page(plan_cursor.as_ref(), 2)
                .await
                .unwrap();
            let Some(last) = page.last() else {
                break;
            };
            let next_cursor = NodeRehomePlanListCursor {
                updated_at: last.updated_at.clone(),
                plan_id: last.plan_id.clone(),
            };
            paged_plans.extend(page.into_iter().map(|plan| plan.plan_id));
            plan_cursor = Some(next_cursor);
        }
        assert_eq!(paged_plans, all_plans);
        assert_eq!(paged_plans.len(), 3);

        let all_entries: Vec<String> = repo
            .list_entries_for_plan("plan-1")
            .await
            .unwrap()
            .into_iter()
            .map(|entry| entry.vm_id)
            .collect();
        let mut paged_entries = Vec::new();
        let mut entry_cursor: Option<NodeRehomePlanEntryCursor> = None;
        loop {
            let page = repo
                .list_entries_for_plan_page("plan-1", entry_cursor.as_ref(), 2)
                .await
                .unwrap();
            let Some(last) = page.last() else {
                break;
            };
            let next_cursor = NodeRehomePlanEntryCursor {
                created_at: last.created_at.clone(),
                vm_id: last.vm_id.clone(),
            };
            paged_entries.extend(page.into_iter().map(|entry| entry.vm_id));
            entry_cursor = Some(next_cursor);
        }
        assert_eq!(paged_entries, all_entries);
        assert_eq!(paged_entries.len(), 6);

        let mut actionable = Vec::new();
        let mut action_cursor: Option<NodeRehomeConvergenceCursor> = None;
        loop {
            let page = repo
                .list_actionable_convergence_candidates_page(action_cursor.as_ref(), 2)
                .await
                .unwrap();
            let Some(last) = page.last() else {
                break;
            };
            let next_cursor = NodeRehomeConvergenceCursor {
                entry_updated_at: last.entry_updated_at.clone(),
                plan_id: last.plan_id.clone(),
                vm_id: last.vm_id.clone(),
            };
            actionable.extend(page.into_iter().map(|row| row.plan_id));
            action_cursor = Some(next_cursor);
        }
        assert_eq!(actionable, vec!["plan-1", "plan-2", "plan-3"]);

        assert!(repo
            .find_bound_entry_for_migration("")
            .await
            .unwrap()
            .is_none());
        assert!(repo
            .find_bound_entry_for_migration("mig-ordinary")
            .await
            .unwrap()
            .is_none());
        let (plan, entry) = repo
            .find_bound_entry_for_migration("mig-bind-shared")
            .await
            .unwrap()
            .expect("bound entry found");
        assert_eq!(plan.plan_id, "plan-2");
        assert_eq!(entry.vm_id, "vm-attn-2");

        // Two entries claiming one migration id fail closed as Conflict.
        sqlx::query(
            "UPDATE node_rehome_plan_entries SET migration_id = 'mig-bind-shared', \
             operation_id = 'op-mig-bind-shared', placement_generation = 3, \
             source_expected_vm_version = 7, destination_expected_vm_version = 7, \
             handoff_epoch = 4, destination_node_id = ? \
             WHERE plan_id = 'plan-3' AND vm_id = 'vm-attn-3'",
        )
        .bind(DST)
        .execute(&db.pool)
        .await
        .unwrap();
        assert!(matches!(
            repo.find_bound_entry_for_migration("mig-bind-shared").await,
            Err(StoreError::Conflict { .. })
        ));
    }
}
