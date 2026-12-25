-- Migration 0018: Core-managed migration destination definition staging
-- ownership and controlled cleanup provenance (P7-5).
--
-- Additive only. The migration record and operation journal remain the
-- durable operation truth; this table records which `vms` row was staged by
-- a destination migration acceptance, its canonical definition fingerprint,
-- and the staging-owned tombstone version created by pre-send cleanup so a
-- later destination preflight can prove the tombstone is staging-owned and
-- revive only that exact row. Physical deletion of `vms` is never performed
-- (operations/migration_records reference it with ON DELETE RESTRICT).
--
-- Rollback is roll-forward only. The pre-0018 binary cannot read this schema,
-- so a binary rollback requires restoring a pre-0018 database backup.

CREATE TABLE migration_destination_staging (
    migration_id TEXT NOT NULL CHECK (length(trim(migration_id)) > 0),
    vm_id TEXT NOT NULL REFERENCES vms(vm_id) ON DELETE RESTRICT,
    operation_id TEXT NOT NULL UNIQUE REFERENCES operations(operation_id) ON DELETE RESTRICT,
    definition_fingerprint TEXT NOT NULL CHECK (length(trim(definition_fingerprint)) > 0),
    definition_json TEXT NOT NULL CHECK (json_valid(definition_json)),
    staged_vm_version INTEGER NOT NULL CHECK (staged_vm_version >= 1),
    state TEXT NOT NULL CHECK (state IN ('staged', 'cleaned', 'activated')),
    cleaned_vm_version INTEGER CHECK (cleaned_vm_version IS NULL OR cleaned_vm_version >= 1),
    activated_vm_version INTEGER CHECK (activated_vm_version IS NULL OR activated_vm_version >= 1),
    staged_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    cleaned_at TEXT,
    activated_at TEXT,
    PRIMARY KEY (migration_id, vm_id),
    CHECK (
        (
            state = 'staged'
            AND cleaned_vm_version IS NULL
            AND activated_vm_version IS NULL
            AND cleaned_at IS NULL
            AND activated_at IS NULL
        )
        OR (
            state = 'cleaned'
            AND cleaned_vm_version IS NOT NULL
            AND activated_vm_version IS NULL
            AND cleaned_at IS NOT NULL
            AND activated_at IS NULL
        )
        OR (
            state = 'activated'
            AND cleaned_vm_version IS NULL
            AND activated_vm_version IS NOT NULL
            AND cleaned_at IS NULL
            AND activated_at IS NOT NULL
        )
    )
) STRICT;

CREATE UNIQUE INDEX migration_destination_staging_one_staged_vm_idx
ON migration_destination_staging(vm_id) WHERE state = 'staged';
CREATE INDEX migration_destination_staging_vm_state_idx
ON migration_destination_staging(vm_id, state, cleaned_vm_version);
