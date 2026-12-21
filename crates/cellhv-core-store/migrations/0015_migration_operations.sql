-- Migration 0015: Core-managed live migration operation family and node-local
-- migration state.
--
-- Extends the journal kind and VM-subject CHECKs with `migrate_vm` and
-- `cancel_migration` (preserving every earlier kind) and adds the
-- migration-specific durable record keyed by `(migration_id, role)` plus an
-- idempotent cancellation marker scoped to the target operation id. The
-- operation journal remains the single operation journal; these tables hold
-- only migration-specific progress/fence state.
--
-- All existing operation rows, rowid order, child references
-- (`operation_steps`, `idempotency_keys`, `operation_recovery_assessments`,
-- `migration_records`, `migration_cancellations`, and `events.operation_id`)
-- and all five operation indexes are preserved. The migration runner disables
-- foreign-key enforcement and validates `foreign_key_check` before commit.
-- Cancellation targets are intentionally not foreign keys: a dispatch-scoped
-- cancellation control may be accepted before the target role record exists
-- and must remain valid for an unknown/not-yet-recorded target.
--
-- Rollback is roll-forward only. The pre-0015 binary cannot read this schema,
-- so a binary rollback requires restoring a pre-0015 database backup.

CREATE TABLE operations_0015 (
    operation_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(operation_id)) > 0),
    kind TEXT NOT NULL CHECK (kind IN (
        'create_vm', 'update_vm', 'delete_vm', 'start_vm', 'stop_vm',
        'reboot_vm', 'attach_volume', 'detach_volume', 'attach_network',
        'detach_network', 'snapshot_volume', 'clone_volume', 'delete_volume',
        'create_volume', 'delete_volume_snapshot', 'resize_volume', 'restore_volume',
        'snapshot_vm', 'restore_snapshot', 'pause_vm', 'resume_vm',
        'migrate_vm', 'cancel_migration'
    )),
    vm_id TEXT REFERENCES vms(vm_id) ON DELETE RESTRICT,
    volume_id TEXT CHECK (volume_id IS NULL OR length(trim(volume_id)) > 0),
    request_fingerprint TEXT NOT NULL CHECK (length(trim(request_fingerprint)) > 0),
    request_json TEXT NOT NULL CHECK (json_valid(request_json)),
    result_json TEXT CHECK (result_json IS NULL OR json_valid(result_json)),
    error_json TEXT CHECK (error_json IS NULL OR json_valid(error_json)),
    status TEXT NOT NULL CHECK (status IN ('accepted', 'running', 'succeeded', 'failed', 'unsupported')),
    retry_count INTEGER NOT NULL DEFAULT 0 CHECK (retry_count >= 0),
    max_retries INTEGER NOT NULL DEFAULT 0 CHECK (max_retries >= 0),
    accepted_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    completed_at TEXT,
    active_attempt_token TEXT CHECK (
        active_attempt_token IS NULL OR (
            length(active_attempt_token) BETWEEN 1 AND 128
            AND active_attempt_token NOT GLOB '*[^!-~]*'
        )
    ),
    completed_attempt_token TEXT CHECK (
        completed_attempt_token IS NULL OR (
            length(completed_attempt_token) BETWEEN 1 AND 128
            AND completed_attempt_token NOT GLOB '*[^!-~]*'
        )
    ),
    requested_by TEXT,
    external_operation_id TEXT,
    request_unix_ms INTEGER,
    legacy_generation INTEGER,
    CHECK ((vm_id IS NOT NULL) <> (volume_id IS NOT NULL)),
    CHECK (
        (
            kind IN (
                'create_vm', 'update_vm', 'delete_vm', 'start_vm', 'stop_vm',
                'reboot_vm', 'attach_volume', 'detach_volume', 'attach_network',
                'detach_network', 'snapshot_vm', 'restore_snapshot',
                'pause_vm', 'resume_vm', 'migrate_vm', 'cancel_migration'
            )
            AND vm_id IS NOT NULL
            AND volume_id IS NULL
        )
        OR (
            kind IN (
                'snapshot_volume', 'clone_volume', 'delete_volume',
                'delete_volume_snapshot', 'create_volume', 'resize_volume', 'restore_volume'
            )
            AND volume_id IS NOT NULL
            AND vm_id IS NULL
        )
    ),
    CHECK (retry_count <= max_retries)
) STRICT;

INSERT INTO operations_0015 (
    operation_id, kind, vm_id, volume_id, request_fingerprint, request_json,
    result_json, error_json, status, retry_count, max_retries, accepted_at,
    completed_at, active_attempt_token, completed_attempt_token, requested_by,
    external_operation_id, request_unix_ms, legacy_generation
)
SELECT
    operation_id, kind, vm_id, volume_id, request_fingerprint, request_json,
    result_json, error_json, status, retry_count, max_retries, accepted_at,
    completed_at, active_attempt_token, completed_attempt_token, requested_by,
    external_operation_id, request_unix_ms, legacy_generation
FROM operations
ORDER BY rowid;

DROP TABLE operations;

ALTER TABLE operations_0015 RENAME TO operations;

CREATE INDEX operations_vm_id_idx ON operations(vm_id);
CREATE INDEX operations_volume_id_idx ON operations(volume_id);
CREATE INDEX operations_recovery_idx ON operations(status, accepted_at, operation_id);
CREATE INDEX operations_listing_idx ON operations(accepted_at, operation_id);
CREATE INDEX operations_volume_recovery_idx
ON operations(volume_id, status, accepted_at, operation_id);

CREATE TABLE migration_records (
    migration_id TEXT NOT NULL CHECK (length(trim(migration_id)) > 0),
    role TEXT NOT NULL CHECK (role IN ('source', 'destination')),
    operation_id TEXT NOT NULL UNIQUE REFERENCES operations(operation_id) ON DELETE RESTRICT,
    vm_id TEXT NOT NULL REFERENCES vms(vm_id) ON DELETE RESTRICT,
    peer_node_id TEXT NOT NULL CHECK (length(trim(peer_node_id)) > 0),
    mode TEXT NOT NULL CHECK (mode IN ('shared_storage_memory')),
    placement_generation INTEGER NOT NULL CHECK (placement_generation >= 1),
    handoff_epoch INTEGER NOT NULL CHECK (handoff_epoch >= 1),
    receiver_url TEXT NOT NULL CHECK (length(trim(receiver_url)) > 0),
    local_phase TEXT NOT NULL CHECK (local_phase IN (
        'accepted', 'prepared', 'transferring', 'cutover_observed',
        'activated', 'completed', 'refused', 'rolled_back', 'needs_attention'
    )),
    intent_recorded_at TEXT,
    intent_cleared_at TEXT,
    intent_clear_reason TEXT,
    send_invoked_at TEXT,
    receiver_ready_at TEXT,
    receive_started_at TEXT,
    receive_completed_at TEXT,
    cutover_observed_at TEXT,
    activation_observed_at TEXT,
    activated_at TEXT,
    refusal_code TEXT,
    refusal_reason TEXT,
    resolution_note TEXT,
    resolution_completed INTEGER CHECK (
        resolution_completed IS NULL OR resolution_completed IN (0, 1)
    ),
    resolution_recorded_at TEXT,
    terminal_at TEXT,
    active INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (migration_id, role),
    CHECK (
        role = 'source'
        OR (
            intent_recorded_at IS NULL
            AND intent_cleared_at IS NULL
            AND intent_clear_reason IS NULL
            AND send_invoked_at IS NULL
        )
    ),
    CHECK ((intent_cleared_at IS NULL) = (intent_clear_reason IS NULL)),
    CHECK ((refusal_code IS NULL) = (refusal_reason IS NULL)),
    CHECK ((resolution_note IS NULL) = (resolution_recorded_at IS NULL)),
    CHECK ((resolution_note IS NULL) = (resolution_completed IS NULL))
) STRICT;

CREATE UNIQUE INDEX migration_records_active_vm_idx
ON migration_records(vm_id) WHERE active = 1;
CREATE INDEX migration_records_vm_role_idx ON migration_records(vm_id, role);
CREATE INDEX migration_records_source_intent_idx
ON migration_records(vm_id, role, intent_recorded_at, intent_cleared_at);
CREATE INDEX migration_records_terminal_idx ON migration_records(active, terminal_at);

CREATE TABLE migration_cancellations (
    operation_id TEXT PRIMARY KEY NOT NULL REFERENCES operations(operation_id) ON DELETE RESTRICT,
    migration_id TEXT NOT NULL CHECK (length(trim(migration_id)) > 0),
    target_role TEXT NOT NULL CHECK (target_role IN ('source', 'destination')),
    target_operation_id TEXT NOT NULL CHECK (length(trim(target_operation_id)) > 0),
    vm_id TEXT NOT NULL REFERENCES vms(vm_id) ON DELETE RESTRICT,
    placement_generation INTEGER NOT NULL CHECK (placement_generation >= 1),
    handoff_epoch INTEGER NOT NULL CHECK (handoff_epoch >= 1),
    requested_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    consumed_at TEXT,
    outcome TEXT CHECK (outcome IS NULL OR outcome IN (
        'pre_send_rollback', 'post_send_forward', 'needs_attention'
    )),
    CHECK ((consumed_at IS NULL) = (outcome IS NULL))
) STRICT;

CREATE UNIQUE INDEX migration_cancellations_target_idx
ON migration_cancellations(target_operation_id);
CREATE INDEX migration_cancellations_vm_idx
ON migration_cancellations(vm_id, requested_at);
