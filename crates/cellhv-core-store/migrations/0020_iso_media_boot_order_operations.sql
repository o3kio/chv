-- Migration 0020: Core journal kinds and attachment projection for stopped-VM
-- ISO media (read-only raw disk) attach/detach and firmware boot-order edits.
--
-- Extends the operation journal kind CHECKs with `attach_iso_media`,
-- `detach_iso_media`, and `update_boot_order` (preserving every earlier kind)
-- as VM-subject desired-state mutation operations.
--
-- Also rebuilds `attachments` to allow `kind = 'media'` while preserving all
-- existing attachment rows and indexes. Media rows are unique only by
-- `(vm_id, attachment_id)` (primary key); a partial media provider-ref index
-- supports lookup by source path without imposing storage's provider-ref
-- uniqueness.
--
-- All existing operation rows, rowid order, child references
-- (`operation_steps`, `idempotency_keys`, `operation_recovery_assessments`,
-- `migration_records`, `migration_cancellations`, and `events.operation_id`)
-- and all five operation indexes are preserved. The migration runner disables
-- foreign-key enforcement and validates `foreign_key_check` before commit.
--
-- Rollback is roll-forward only. The pre-0020 binary cannot read this schema,
-- so a binary rollback requires restoring a pre-0020 database backup.

CREATE TABLE attachments_0020 (
    attachment_id TEXT NOT NULL,
    vm_id TEXT NOT NULL REFERENCES vms(vm_id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('network', 'storage', 'media')),
    provider_ref TEXT NOT NULL,
    requested_state TEXT NOT NULL,
    observed_state TEXT NOT NULL,
    resource_version INTEGER NOT NULL CHECK (resource_version >= 1),
    PRIMARY KEY (vm_id, attachment_id)
) STRICT;

INSERT INTO attachments_0020 (
    attachment_id, vm_id, kind, provider_ref, requested_state, observed_state,
    resource_version
)
SELECT
    attachment_id, vm_id, kind, provider_ref, requested_state, observed_state,
    resource_version
FROM attachments
ORDER BY vm_id, attachment_id;

DROP TABLE attachments;

ALTER TABLE attachments_0020 RENAME TO attachments;

CREATE INDEX attachments_vm_kind_idx ON attachments(vm_id, kind);
CREATE UNIQUE INDEX attachments_storage_provider_ref_idx
ON attachments(vm_id, provider_ref)
WHERE kind = 'storage';
CREATE INDEX attachments_media_provider_ref_idx
ON attachments(vm_id, provider_ref)
WHERE kind = 'media';

CREATE TABLE operations_0020 (
    operation_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(operation_id)) > 0),
    kind TEXT NOT NULL CHECK (kind IN (
        'create_vm', 'update_vm', 'delete_vm', 'start_vm', 'stop_vm',
        'reboot_vm', 'attach_volume', 'detach_volume', 'attach_network',
        'detach_network', 'replace_network_attachment', 'snapshot_volume',
        'clone_volume', 'delete_volume', 'create_volume',
        'delete_volume_snapshot', 'resize_volume', 'restore_volume',
        'snapshot_vm', 'restore_snapshot', 'pause_vm', 'resume_vm',
        'migrate_vm', 'cancel_migration', 'inject_nmi_vm',
        'attach_iso_media', 'detach_iso_media', 'update_boot_order'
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
                'detach_network', 'replace_network_attachment', 'snapshot_vm',
                'restore_snapshot', 'pause_vm', 'resume_vm', 'migrate_vm',
                'cancel_migration', 'inject_nmi_vm', 'attach_iso_media',
                'detach_iso_media', 'update_boot_order'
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

INSERT INTO operations_0020 (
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

ALTER TABLE operations_0020 RENAME TO operations;

CREATE INDEX operations_vm_id_idx ON operations(vm_id);
CREATE INDEX operations_volume_id_idx ON operations(volume_id);
CREATE INDEX operations_recovery_idx ON operations(status, accepted_at, operation_id);
CREATE INDEX operations_listing_idx ON operations(accepted_at, operation_id);
CREATE INDEX operations_volume_recovery_idx
ON operations(volume_id, status, accepted_at, operation_id);
