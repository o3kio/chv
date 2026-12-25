-- P7-6 (#871/#1050 row 6): durable CP-driven node re-home plans and per-VM
-- entries (core-managed-live-migration-design §6.2, day2 phase D plan §2.6).
--
-- Additive only. A re-home plan is created only by an explicit operator drain
-- request on a core-managed node; node health degradation, heartbeat loss,
-- partition, scheduling pause, and maintenance entry never create a plan. A
-- plan records the drain intent context and a bounded, level-triggered,
-- resumable per-VM plan durable across CP restart. It never performs a
-- migration or stop itself, never changes node desired state, and never
-- auto-enters Cordoned/Maintenance.
--
-- At most one unresolved plan (Active/Blocked/NeedsAttention) exists per node;
-- terminal Completed/Cancelled plans remain as history and permit a later
-- explicit plan. A plan's identity and normalized request context are
-- immutable so a replay can reuse the plan but a conflicting request refuses
-- rather than overwriting or silently cancelling it.
CREATE TABLE IF NOT EXISTS node_rehome_plans (
    plan_id TEXT PRIMARY KEY CHECK (length(trim(plan_id)) > 0),
    node_id TEXT NOT NULL REFERENCES nodes (node_id) ON DELETE RESTRICT,
    -- Explicit operator destination target; NULL means placement may select a
    -- candidate under the normal placement predicate. Never silently changed.
    target_node_id TEXT REFERENCES nodes (node_id) ON DELETE RESTRICT,
    state TEXT NOT NULL CHECK (
        state IN ('Active', 'Blocked', 'NeedsAttention', 'Completed', 'Cancelled')
    ),
    allow_workload_stop INTEGER NOT NULL DEFAULT 0
        CHECK (allow_workload_stop IN (0, 1)),
    requested_by TEXT,
    requested_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    reason TEXT,
    -- Optional link to the DrainNode operation that requested the plan.
    operation_id TEXT CHECK (operation_id IS NULL OR length(trim(operation_id)) > 0),
    refusal_code TEXT,
    refusal_reason TEXT,
    error_message TEXT,
    -- CAS generation; every mutating plan transition increments it.
    generation INTEGER NOT NULL DEFAULT 1 CHECK (generation > 0),
    -- Fresh node-empty proof required before Completed. The proof timestamp is
    -- a server observation in Unix milliseconds; freshness and evidence are
    -- persisted so an operator can audit why Completed was accepted.
    node_empty_proof_observed_at_ms INTEGER
        CHECK (node_empty_proof_observed_at_ms IS NULL OR node_empty_proof_observed_at_ms > 0),
    node_empty_proof_recorded_at TEXT,
    node_empty_proof_fresh_until_ms INTEGER
        CHECK (node_empty_proof_fresh_until_ms IS NULL OR node_empty_proof_fresh_until_ms > 0),
    node_empty_proof_evidence_json TEXT,
    cancel_requested_at TEXT,
    cancel_requested_by TEXT,
    cancel_reason TEXT,
    cancelled_at TEXT,
    cancelled_by TEXT,
    resolved_at TEXT,
    resolved_by TEXT,
    resolution_reason TEXT,
    resumed_at TEXT,
    resumed_by TEXT,
    resume_reason TEXT,
    updated_by TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    completed_at TEXT,
    CHECK (target_node_id IS NULL OR target_node_id <> node_id),
    CHECK (
        state <> 'Completed'
        OR (
            node_empty_proof_observed_at_ms IS NOT NULL
            AND node_empty_proof_recorded_at IS NOT NULL
            AND node_empty_proof_fresh_until_ms IS NOT NULL
            AND node_empty_proof_evidence_json IS NOT NULL
            AND length(trim(node_empty_proof_evidence_json)) > 0
            AND completed_at IS NOT NULL
        )
    ),
    CHECK (
        state <> 'Cancelled'
        OR (
            cancelled_at IS NOT NULL
            AND cancel_reason IS NOT NULL
            AND length(trim(cancel_reason)) > 0
        )
    )
);

-- One unresolved plan per node (governance: no silent overwrite/cancel).
CREATE UNIQUE INDEX IF NOT EXISTS node_rehome_plans_one_unresolved_node_idx
    ON node_rehome_plans (node_id)
    WHERE state IN ('Active', 'Blocked', 'NeedsAttention');

CREATE INDEX IF NOT EXISTS node_rehome_plans_node_state_idx
    ON node_rehome_plans (node_id, state, updated_at DESC);

CREATE INDEX IF NOT EXISTS node_rehome_plans_unresolved_updated_idx
    ON node_rehome_plans (updated_at, plan_id)
    WHERE state IN ('Active', 'Blocked', 'NeedsAttention');

CREATE INDEX IF NOT EXISTS node_rehome_plans_operation_idx
    ON node_rehome_plans (operation_id)
    WHERE operation_id IS NOT NULL;

-- Per-VM durable re-home entry. A VM appears at most once per plan. The row
-- records the preflight refusal/error truthfully, then the exact P7-5 Core
-- migration/operation identity and immutable fence set once a migration is
-- claimed. Final entry outcomes are derived from the linked migration lane
-- and durable proof rows, never invented by the plan.
CREATE TABLE IF NOT EXISTS node_rehome_plan_entries (
    plan_id TEXT NOT NULL REFERENCES node_rehome_plans (plan_id) ON DELETE CASCADE,
    vm_id TEXT NOT NULL REFERENCES vms (vm_id) ON DELETE RESTRICT,
    state TEXT NOT NULL CHECK (
        state IN (
            'Pending', 'Preflighting', 'Migrating', 'Completed', 'Blocked',
            'Failed', 'RolledBack', 'NeedsAttention', 'Cancelled'
        )
    ),
    destination_node_id TEXT REFERENCES nodes (node_id) ON DELETE RESTRICT,
    migration_id TEXT CHECK (migration_id IS NULL OR length(trim(migration_id)) > 0),
    operation_id TEXT CHECK (operation_id IS NULL OR length(trim(operation_id)) > 0),
    placement_generation INTEGER
        CHECK (placement_generation IS NULL OR placement_generation > 0),
    source_expected_vm_version INTEGER
        CHECK (source_expected_vm_version IS NULL OR source_expected_vm_version > 0),
    destination_expected_vm_version INTEGER
        CHECK (destination_expected_vm_version IS NULL OR destination_expected_vm_version > 0),
    handoff_epoch INTEGER CHECK (handoff_epoch IS NULL OR handoff_epoch > 0),
    preflight_report_json TEXT,
    refusal_code TEXT,
    refusal_reason TEXT,
    error_message TEXT,
    requested_by TEXT,
    updated_by TEXT,
    resolved_at TEXT,
    resolved_by TEXT,
    resolution_reason TEXT,
    cancelled_at TEXT,
    cancelled_by TEXT,
    cancel_reason TEXT,
    started_at TEXT,
    completed_at TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    -- CAS generation; every mutating entry transition increments it.
    generation INTEGER NOT NULL DEFAULT 1 CHECK (generation > 0),
    PRIMARY KEY (plan_id, vm_id),
    CHECK (destination_node_id IS NULL OR length(trim(destination_node_id)) > 0),
    CHECK (
        state <> 'Migrating'
        OR (
            destination_node_id IS NOT NULL
            AND migration_id IS NOT NULL
            AND operation_id IS NOT NULL
            AND placement_generation IS NOT NULL
            AND source_expected_vm_version IS NOT NULL
            AND destination_expected_vm_version IS NOT NULL
            AND handoff_epoch IS NOT NULL
        )
    ),
    CHECK (state <> 'Completed' OR completed_at IS NOT NULL),
    CHECK (
        state <> 'NeedsAttention'
        OR (
            error_message IS NOT NULL
            AND length(trim(error_message)) > 0
        )
        OR (
            refusal_reason IS NOT NULL
            AND length(trim(refusal_reason)) > 0
        )
    ),
    CHECK (
        state <> 'Cancelled'
        OR (
            cancelled_at IS NOT NULL
            AND cancel_reason IS NOT NULL
            AND length(trim(cancel_reason)) > 0
        )
    )
);

-- At most one in-flight entry per plan. Preflighting is included because it
-- is an in-flight scheduling slot; a second attempt cannot start until the
-- first either claims Migrating, blocks/fails, or is cancelled.
CREATE UNIQUE INDEX IF NOT EXISTS node_rehome_plan_entries_one_in_flight_idx
    ON node_rehome_plan_entries (plan_id)
    WHERE state IN ('Preflighting', 'Migrating');

CREATE INDEX IF NOT EXISTS node_rehome_plan_entries_plan_state_idx
    ON node_rehome_plan_entries (plan_id, state, updated_at);

CREATE INDEX IF NOT EXISTS node_rehome_plan_entries_vm_idx
    ON node_rehome_plan_entries (vm_id, created_at DESC);

CREATE INDEX IF NOT EXISTS node_rehome_plan_entries_migration_idx
    ON node_rehome_plan_entries (migration_id)
    WHERE migration_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS node_rehome_plan_entries_operation_idx
    ON node_rehome_plan_entries (operation_id)
    WHERE operation_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS node_rehome_plan_entries_destination_idx
    ON node_rehome_plan_entries (destination_node_id)
    WHERE destination_node_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS node_rehome_plan_entries_unresolved_idx
    ON node_rehome_plan_entries (state, updated_at)
    WHERE state IN ('Preflighting', 'Migrating', 'NeedsAttention');

-- Plan identity and normalized request context are immutable; replay reuses
-- the row and conflicting input refuses instead of overwriting or cancelling.
CREATE TRIGGER IF NOT EXISTS trg_node_rehome_plans_identity_immutable
BEFORE UPDATE OF
    plan_id,
    node_id,
    target_node_id,
    allow_workload_stop,
    requested_by,
    requested_at,
    operation_id
ON node_rehome_plans
WHEN
    OLD.plan_id IS NOT NEW.plan_id
    OR OLD.node_id IS NOT NEW.node_id
    OR OLD.target_node_id IS NOT NEW.target_node_id
    OR OLD.allow_workload_stop IS NOT NEW.allow_workload_stop
    OR OLD.requested_by IS NOT NEW.requested_by
    OR OLD.requested_at IS NOT NEW.requested_at
    OR OLD.operation_id IS NOT NEW.operation_id
BEGIN
    SELECT RAISE(ABORT, 'REHOME_PLAN_IDENTITY_IMMUTABLE');
END;

-- Once an entry is bound to a migration attempt its plan/vm identity,
-- destination, and P7-5 fence set are immutable for the life of the row.
CREATE TRIGGER IF NOT EXISTS trg_node_rehome_plan_entries_binding_immutable
BEFORE UPDATE OF
    plan_id,
    vm_id,
    destination_node_id,
    migration_id,
    operation_id,
    placement_generation,
    source_expected_vm_version,
    destination_expected_vm_version,
    handoff_epoch,
    preflight_report_json
ON node_rehome_plan_entries
WHEN
    OLD.migration_id IS NOT NULL
    AND (
        OLD.plan_id IS NOT NEW.plan_id
        OR OLD.vm_id IS NOT NEW.vm_id
        OR OLD.destination_node_id IS NOT NEW.destination_node_id
        OR OLD.migration_id IS NOT NEW.migration_id
        OR OLD.operation_id IS NOT NEW.operation_id
        OR OLD.placement_generation IS NOT NEW.placement_generation
        OR OLD.source_expected_vm_version IS NOT NEW.source_expected_vm_version
        OR OLD.destination_expected_vm_version IS NOT NEW.destination_expected_vm_version
        OR OLD.handoff_epoch IS NOT NEW.handoff_epoch
        OR OLD.preflight_report_json IS NOT NEW.preflight_report_json
    )
BEGIN
    SELECT RAISE(ABORT, 'REHOME_ENTRY_BINDING_IMMUTABLE');
END;
