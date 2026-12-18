-- Migration 0013: core-managed VM snapshot restore operation.
--
-- Extends the journal kind and VM-subject CHECKs with `restore_snapshot`
-- (preserving `restore_volume` from 0012 and all earlier kinds) while
-- preserving every existing row (including VM and volume subjects from prior
-- migrations), acceptance rowid order, and all five indexes created by
-- 0007/0008/0009/0010/0011. No execution is enabled by this migration alone;
-- the runtime and CP/BFF gates change in code.
--
-- Rollback is roll-forward only. The pre-0013 binary cannot read this schema
-- (earlier migrations are immutable), so a binary rollback requires restoring
-- a pre-0013 database backup. A VM snapshot restore overwrites VM runtime
-- state, so rollback must also account for restored VM state rather than
-- assuming rows alone describe live state.

CREATE TABLE operations_0013 (
    operation_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(operation_id)) > 0),
    kind TEXT NOT NULL CHECK (kind IN (
        'create_vm', 'update_vm', 'delete_vm', 'start_vm', 'stop_vm',
        'reboot_vm', 'attach_volume', 'detach_volume', 'attach_network',
        'detach_network', 'snapshot_volume', 'clone_volume', 'delete_volume',
        'create_volume', 'delete_volume_snapshot', 'resize_volume', 'restore_volume',
        'snapshot_vm', 'restore_snapshot'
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
                'detach_network', 'snapshot_vm', 'restore_snapshot'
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

INSERT INTO operations_0013 (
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

ALTER TABLE operations_0013 RENAME TO operations;

CREATE INDEX operations_vm_id_idx ON operations(vm_id);
CREATE INDEX operations_volume_id_idx ON operations(volume_id);
CREATE INDEX operations_recovery_idx ON operations(status, accepted_at, operation_id);
CREATE INDEX operations_listing_idx ON operations(accepted_at, operation_id);
CREATE INDEX operations_volume_recovery_idx
ON operations(volume_id, status, accepted_at, operation_id);
