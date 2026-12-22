
CREATE TABLE migration_records_0016 (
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
        'activated', 'completed', 'refused', 'rolled_back',
        'cleanup_pending', 'needs_attention'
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
    CHECK (refusal_code IS NULL OR length(trim(refusal_code)) > 0),
    CHECK (refusal_reason IS NULL OR length(trim(refusal_reason)) > 0),
    CHECK (
        local_phase NOT IN ('cleanup_pending', 'needs_attention')
        OR (
            refusal_code IS NOT NULL
            AND length(trim(refusal_code)) > 0
            AND refusal_reason IS NOT NULL
            AND length(trim(refusal_reason)) > 0
        )
    ),
    CHECK (
        local_phase NOT IN ('cleanup_pending', 'needs_attention')
        OR (active = 1 AND terminal_at IS NULL)
    ),
    CHECK ((resolution_note IS NULL) = (resolution_recorded_at IS NULL)),
    CHECK ((resolution_note IS NULL) = (resolution_completed IS NULL))
) STRICT;

INSERT INTO migration_records_0016 (
    migration_id, role, operation_id, vm_id, peer_node_id, mode,
    placement_generation, handoff_epoch, receiver_url, local_phase,
    intent_recorded_at, intent_cleared_at, intent_clear_reason, send_invoked_at,
    receiver_ready_at, receive_started_at, receive_completed_at,
    cutover_observed_at, activation_observed_at, activated_at,
    refusal_code, refusal_reason, resolution_note, resolution_completed,
    resolution_recorded_at, terminal_at, active, created_at, updated_at
)
SELECT
    migration_id, role, operation_id, vm_id, peer_node_id, mode,
    placement_generation, handoff_epoch, receiver_url, local_phase,
    intent_recorded_at, intent_cleared_at, intent_clear_reason, send_invoked_at,
    receiver_ready_at, receive_started_at, receive_completed_at,
    cutover_observed_at, activation_observed_at, activated_at,
    refusal_code, refusal_reason, resolution_note, resolution_completed,
    resolution_recorded_at, terminal_at, active, created_at, updated_at
FROM migration_records
ORDER BY rowid;

DROP TABLE migration_records;

ALTER TABLE migration_records_0016 RENAME TO migration_records;

CREATE UNIQUE INDEX migration_records_active_vm_idx
ON migration_records(vm_id) WHERE active = 1;
CREATE INDEX migration_records_vm_role_idx ON migration_records(vm_id, role);
CREATE INDEX migration_records_source_intent_idx
ON migration_records(vm_id, role, intent_recorded_at, intent_cleared_at);
CREATE INDEX migration_records_terminal_idx ON migration_records(active, terminal_at);
