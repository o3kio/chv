-- Migration 0007: subject-aware operation journal (E04 PR1).
--
-- The operations table previously required a non-null `vm_id`. Snapshot and
-- clone operations are volume-subject operations and have no VM identity, so
-- the journal is rebuilt with a nullable VM identity plus a nullable volume
-- identity and a subject CHECK. Every existing row is copied as a VM-subject
-- operation with `volume_id = NULL`; no accepted/terminal state, request,
-- attempt token, or metadata changes.
--
-- The kind CHECK is extended with `snapshot_volume`, `clone_volume`, and
-- `snapshot_vm`. No execution is enabled by this migration: the runtime still
-- refuses these kinds as Unsupported.
--
-- Rollback is roll-forward only. The pre-E04 binary cannot read this schema
-- (0001-0006 are immutable), so a binary rollback requires restoring the
-- pre-E04 database backup. The feature remains disabled until the executor
-- path lands in a later E04 PR.
--
-- This migration rebuilds a table referenced by operation_steps,
-- idempotency_keys, operation_recovery_assessments, and events. The store
-- disables foreign-key *enforcement* around the upgrade transaction (SQLite's
-- documented table-rebuild procedure) and runs `PRAGMA foreign_key_check`
-- plus full journal validation before commit, so a broken reference fails the
-- upgrade closed.

CREATE TABLE operations_0007 (
    operation_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(operation_id)) > 0),
    kind TEXT NOT NULL CHECK (kind IN (
        'create_vm', 'update_vm', 'delete_vm', 'start_vm', 'stop_vm',
        'reboot_vm', 'attach_volume', 'detach_volume', 'attach_network',
        'detach_network', 'snapshot_volume', 'clone_volume', 'snapshot_vm'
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
                'detach_network', 'snapshot_vm'
            )
            AND vm_id IS NOT NULL
            AND volume_id IS NULL
        )
        OR (
            kind IN ('snapshot_volume', 'clone_volume')
            AND volume_id IS NOT NULL
            AND vm_id IS NULL
        )
    ),
    CHECK (retry_count <= max_retries)
) STRICT;

INSERT INTO operations_0007 (
    operation_id, kind, vm_id, volume_id, request_fingerprint, request_json,
    result_json, error_json, status, retry_count, max_retries, accepted_at,
    completed_at, active_attempt_token, completed_attempt_token, requested_by,
    external_operation_id, request_unix_ms, legacy_generation
)
SELECT
    operation_id, kind, vm_id, NULL, request_fingerprint, request_json,
    result_json, error_json, status, retry_count, max_retries, accepted_at,
    completed_at, active_attempt_token, completed_attempt_token, requested_by,
    external_operation_id, request_unix_ms, legacy_generation
FROM operations
-- Preserve the pre-migration rowid acceptance order: the acceptance-order
-- queries (`latest_create_columns`) use `ORDER BY rowid DESC`.
ORDER BY rowid;

DROP TABLE operations;

ALTER TABLE operations_0007 RENAME TO operations;

-- 0005's indexes lived on the dropped table and are recreated here. The
-- volume indexes serve journal scans and idempotency/subject lookups for the
-- volume-subject operations introduced by this migration.
CREATE INDEX operations_vm_id_idx ON operations(vm_id);
CREATE INDEX operations_volume_id_idx ON operations(volume_id);
CREATE INDEX operations_recovery_idx ON operations(status, accepted_at, operation_id);
CREATE INDEX operations_listing_idx ON operations(accepted_at, operation_id);
CREATE INDEX operations_volume_recovery_idx
ON operations(volume_id, status, accepted_at, operation_id);
