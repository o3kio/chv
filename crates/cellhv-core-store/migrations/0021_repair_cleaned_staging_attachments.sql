-- Migration 0021: repair missing attachment projection rows for cleaned
-- migration destination staging tombstones (issue #1397).
--
-- Before this fix, `cleanup_migration_destination_staging` soft-deleted the
-- staging-owned VM row while deleting all of its `attachments` rows. The
-- preserved `definition_json` still referenced those attachments, so strict
-- startup validation (`validate_vm_rows`) rejected the authority on reopen.
--
-- This migration is additive and narrowly scoped: it backfills only missing
-- attachment projection rows derived from `definition_json` for exact cleaned
-- destination staging tombstones. Every INSERT is gated on full provenance:
--   * `migration_destination_staging.state = 'cleaned'` with a non-null
--     `cleaned_vm_version = staged_vm_version + 1` and no activation fields;
--   * the staging row binds to its deterministic destination migration
--     record/operation and the operation request carries the destination VM
--     definition;
--   * staging `definition_json` has canonical stopped/unknown power state,
--     identity/version matching the staging columns, and array-valued
--     storage/network/media lists (absent media is treated as an empty list);
--   * the VM row is a soft-deleted tombstone (`deleted_at IS NOT NULL`) whose
--     identity, version, requested power state, observed power state columns,
--     and attachment arrays exactly match its own `definition_json`, and whose
--     version equals `cleaned_vm_version`;
--   * the staging and tombstone storage/network/media arrays are byte-equal
--     after JSON normalization;
--   * rows are inserted only when no attachment row already exists for that
--     `(vm_id, attachment_id)` pair, leaving existing projection rows untouched.
--
-- Inserted rows follow the `insert_attachments` projection conventions:
-- requested_state='attached', observed_state='unknown', and
-- resource_version equal to the tombstone definition resource version.
--
-- Rollback is roll-forward only. This migration only inserts missing rows and
-- does not modify the schema; a pre-0021 binary can still read the resulting
-- database.

WITH exact_cleaned_staging_tombstones AS (
    SELECT
        staging.migration_id AS migration_id,
        staging.vm_id AS vm_id,
        v.definition_json AS vm_definition_json,
        v.resource_version AS resource_version
    FROM migration_destination_staging AS staging
    JOIN vms AS v ON v.vm_id = staging.vm_id
    WHERE staging.state = 'cleaned'
      AND staging.cleaned_at IS NOT NULL
      AND staging.cleaned_vm_version IS NOT NULL
      AND staging.cleaned_vm_version = staging.staged_vm_version + 1
      AND staging.activated_vm_version IS NULL
      AND staging.activated_at IS NULL
      AND json_extract(staging.definition_json, '$.id') = staging.vm_id
      AND json_extract(staging.definition_json, '$.resource_version') = staging.staged_vm_version
      AND json_extract(staging.definition_json, '$.requested_power_state') = 'stopped'
      AND json_extract(staging.definition_json, '$.observed_power_state') = 'unknown'
      AND staging.operation_id = 'migration:' || staging.migration_id || ':destination'
      AND EXISTS (
          SELECT 1
          FROM migration_records AS record
          WHERE record.migration_id = staging.migration_id
            AND record.role = 'destination'
            AND record.operation_id = staging.operation_id
            AND record.vm_id = staging.vm_id
      )
      AND EXISTS (
          SELECT 1
          FROM operations AS operation
          WHERE operation.operation_id = staging.operation_id
            AND operation.kind = 'migrate_vm'
            AND operation.vm_id = staging.vm_id
            AND json_extract(operation.request_json, '$.command.command') = 'migrate_vm'
            AND json_type(operation.request_json, '$.command.destination_vm_definition') = 'object'
      )
      AND v.deleted_at IS NOT NULL
      AND v.resource_version = staging.cleaned_vm_version
      AND v.requested_power_state = 'stopped'
      AND json_extract(v.definition_json, '$.id') = v.vm_id
      AND json_extract(v.definition_json, '$.resource_version') = v.resource_version
      AND json_extract(v.definition_json, '$.requested_power_state') = v.requested_power_state
      AND json_extract(v.definition_json, '$.observed_power_state') = v.observed_power_state
      AND json_type(staging.definition_json, '$.storage') = 'array'
      AND json_type(staging.definition_json, '$.networks') = 'array'
      AND (
          json_type(staging.definition_json, '$.media') IS NULL
          OR json_type(staging.definition_json, '$.media') = 'array'
      )
      AND json_type(v.definition_json, '$.storage') = 'array'
      AND json_type(v.definition_json, '$.networks') = 'array'
      AND (
          json_type(v.definition_json, '$.media') IS NULL
          OR json_type(v.definition_json, '$.media') = 'array'
      )
      -- Equivalent to json(coalesce(json_extract(...), '[]')) while keeping
      -- malformed non-array values from raising inside json() before the
      -- type predicates above can reject the row.
      AND json(CASE WHEN json_type(staging.definition_json, '$.storage') = 'array' THEN json_extract(staging.definition_json, '$.storage') ELSE '[]' END)
        = json(CASE WHEN json_type(v.definition_json, '$.storage') = 'array' THEN json_extract(v.definition_json, '$.storage') ELSE '[]' END)
      AND json(CASE WHEN json_type(staging.definition_json, '$.networks') = 'array' THEN json_extract(staging.definition_json, '$.networks') ELSE '[]' END)
        = json(CASE WHEN json_type(v.definition_json, '$.networks') = 'array' THEN json_extract(v.definition_json, '$.networks') ELSE '[]' END)
      AND json(CASE WHEN json_type(staging.definition_json, '$.media') = 'array' THEN json_extract(staging.definition_json, '$.media') ELSE '[]' END)
        = json(CASE WHEN json_type(v.definition_json, '$.media') = 'array' THEN json_extract(v.definition_json, '$.media') ELSE '[]' END)
)
INSERT INTO attachments (
    attachment_id, vm_id, kind, provider_ref, requested_state, observed_state,
    resource_version
)
SELECT
    json_extract(item.value, '$.attachment_id'),
    exact.vm_id,
    'storage',
    json_extract(item.value, '$.storage_ref'),
    'attached',
    'unknown',
    exact.resource_version
FROM exact_cleaned_staging_tombstones AS exact
JOIN json_each(exact.vm_definition_json, '$.storage') AS item
WHERE typeof(json_extract(item.value, '$.attachment_id')) = 'text'
  AND typeof(json_extract(item.value, '$.storage_ref')) = 'text'
  AND NOT EXISTS (
      SELECT 1
      FROM attachments AS existing
      WHERE existing.vm_id = exact.vm_id
        AND existing.attachment_id = json_extract(item.value, '$.attachment_id')
  )
ORDER BY exact.migration_id, exact.vm_id, item.key;

WITH exact_cleaned_staging_tombstones AS (
    SELECT
        staging.migration_id AS migration_id,
        staging.vm_id AS vm_id,
        v.definition_json AS vm_definition_json,
        v.resource_version AS resource_version
    FROM migration_destination_staging AS staging
    JOIN vms AS v ON v.vm_id = staging.vm_id
    WHERE staging.state = 'cleaned'
      AND staging.cleaned_at IS NOT NULL
      AND staging.cleaned_vm_version IS NOT NULL
      AND staging.cleaned_vm_version = staging.staged_vm_version + 1
      AND staging.activated_vm_version IS NULL
      AND staging.activated_at IS NULL
      AND json_extract(staging.definition_json, '$.id') = staging.vm_id
      AND json_extract(staging.definition_json, '$.resource_version') = staging.staged_vm_version
      AND json_extract(staging.definition_json, '$.requested_power_state') = 'stopped'
      AND json_extract(staging.definition_json, '$.observed_power_state') = 'unknown'
      AND staging.operation_id = 'migration:' || staging.migration_id || ':destination'
      AND EXISTS (
          SELECT 1
          FROM migration_records AS record
          WHERE record.migration_id = staging.migration_id
            AND record.role = 'destination'
            AND record.operation_id = staging.operation_id
            AND record.vm_id = staging.vm_id
      )
      AND EXISTS (
          SELECT 1
          FROM operations AS operation
          WHERE operation.operation_id = staging.operation_id
            AND operation.kind = 'migrate_vm'
            AND operation.vm_id = staging.vm_id
            AND json_extract(operation.request_json, '$.command.command') = 'migrate_vm'
            AND json_type(operation.request_json, '$.command.destination_vm_definition') = 'object'
      )
      AND v.deleted_at IS NOT NULL
      AND v.resource_version = staging.cleaned_vm_version
      AND v.requested_power_state = 'stopped'
      AND json_extract(v.definition_json, '$.id') = v.vm_id
      AND json_extract(v.definition_json, '$.resource_version') = v.resource_version
      AND json_extract(v.definition_json, '$.requested_power_state') = v.requested_power_state
      AND json_extract(v.definition_json, '$.observed_power_state') = v.observed_power_state
      AND json_type(staging.definition_json, '$.storage') = 'array'
      AND json_type(staging.definition_json, '$.networks') = 'array'
      AND (
          json_type(staging.definition_json, '$.media') IS NULL
          OR json_type(staging.definition_json, '$.media') = 'array'
      )
      AND json_type(v.definition_json, '$.storage') = 'array'
      AND json_type(v.definition_json, '$.networks') = 'array'
      AND (
          json_type(v.definition_json, '$.media') IS NULL
          OR json_type(v.definition_json, '$.media') = 'array'
      )
      AND json(CASE WHEN json_type(staging.definition_json, '$.storage') = 'array' THEN json_extract(staging.definition_json, '$.storage') ELSE '[]' END)
        = json(CASE WHEN json_type(v.definition_json, '$.storage') = 'array' THEN json_extract(v.definition_json, '$.storage') ELSE '[]' END)
      AND json(CASE WHEN json_type(staging.definition_json, '$.networks') = 'array' THEN json_extract(staging.definition_json, '$.networks') ELSE '[]' END)
        = json(CASE WHEN json_type(v.definition_json, '$.networks') = 'array' THEN json_extract(v.definition_json, '$.networks') ELSE '[]' END)
      AND json(CASE WHEN json_type(staging.definition_json, '$.media') = 'array' THEN json_extract(staging.definition_json, '$.media') ELSE '[]' END)
        = json(CASE WHEN json_type(v.definition_json, '$.media') = 'array' THEN json_extract(v.definition_json, '$.media') ELSE '[]' END)
)
INSERT INTO attachments (
    attachment_id, vm_id, kind, provider_ref, requested_state, observed_state,
    resource_version
)
SELECT
    json_extract(item.value, '$.attachment_id'),
    exact.vm_id,
    'network',
    json_extract(item.value, '$.network_ref'),
    'attached',
    'unknown',
    exact.resource_version
FROM exact_cleaned_staging_tombstones AS exact
JOIN json_each(exact.vm_definition_json, '$.networks') AS item
WHERE typeof(json_extract(item.value, '$.attachment_id')) = 'text'
  AND typeof(json_extract(item.value, '$.network_ref')) = 'text'
  AND NOT EXISTS (
      SELECT 1
      FROM attachments AS existing
      WHERE existing.vm_id = exact.vm_id
        AND existing.attachment_id = json_extract(item.value, '$.attachment_id')
  )
ORDER BY exact.migration_id, exact.vm_id, item.key;

WITH exact_cleaned_staging_tombstones AS (
    SELECT
        staging.migration_id AS migration_id,
        staging.vm_id AS vm_id,
        v.definition_json AS vm_definition_json,
        v.resource_version AS resource_version
    FROM migration_destination_staging AS staging
    JOIN vms AS v ON v.vm_id = staging.vm_id
    WHERE staging.state = 'cleaned'
      AND staging.cleaned_at IS NOT NULL
      AND staging.cleaned_vm_version IS NOT NULL
      AND staging.cleaned_vm_version = staging.staged_vm_version + 1
      AND staging.activated_vm_version IS NULL
      AND staging.activated_at IS NULL
      AND json_extract(staging.definition_json, '$.id') = staging.vm_id
      AND json_extract(staging.definition_json, '$.resource_version') = staging.staged_vm_version
      AND json_extract(staging.definition_json, '$.requested_power_state') = 'stopped'
      AND json_extract(staging.definition_json, '$.observed_power_state') = 'unknown'
      AND staging.operation_id = 'migration:' || staging.migration_id || ':destination'
      AND EXISTS (
          SELECT 1
          FROM migration_records AS record
          WHERE record.migration_id = staging.migration_id
            AND record.role = 'destination'
            AND record.operation_id = staging.operation_id
            AND record.vm_id = staging.vm_id
      )
      AND EXISTS (
          SELECT 1
          FROM operations AS operation
          WHERE operation.operation_id = staging.operation_id
            AND operation.kind = 'migrate_vm'
            AND operation.vm_id = staging.vm_id
            AND json_extract(operation.request_json, '$.command.command') = 'migrate_vm'
            AND json_type(operation.request_json, '$.command.destination_vm_definition') = 'object'
      )
      AND v.deleted_at IS NOT NULL
      AND v.resource_version = staging.cleaned_vm_version
      AND v.requested_power_state = 'stopped'
      AND json_extract(v.definition_json, '$.id') = v.vm_id
      AND json_extract(v.definition_json, '$.resource_version') = v.resource_version
      AND json_extract(v.definition_json, '$.requested_power_state') = v.requested_power_state
      AND json_extract(v.definition_json, '$.observed_power_state') = v.observed_power_state
      AND json_type(staging.definition_json, '$.storage') = 'array'
      AND json_type(staging.definition_json, '$.networks') = 'array'
      AND (
          json_type(staging.definition_json, '$.media') IS NULL
          OR json_type(staging.definition_json, '$.media') = 'array'
      )
      AND json_type(v.definition_json, '$.storage') = 'array'
      AND json_type(v.definition_json, '$.networks') = 'array'
      AND (
          json_type(v.definition_json, '$.media') IS NULL
          OR json_type(v.definition_json, '$.media') = 'array'
      )
      AND json(CASE WHEN json_type(staging.definition_json, '$.storage') = 'array' THEN json_extract(staging.definition_json, '$.storage') ELSE '[]' END)
        = json(CASE WHEN json_type(v.definition_json, '$.storage') = 'array' THEN json_extract(v.definition_json, '$.storage') ELSE '[]' END)
      AND json(CASE WHEN json_type(staging.definition_json, '$.networks') = 'array' THEN json_extract(staging.definition_json, '$.networks') ELSE '[]' END)
        = json(CASE WHEN json_type(v.definition_json, '$.networks') = 'array' THEN json_extract(v.definition_json, '$.networks') ELSE '[]' END)
      AND json(CASE WHEN json_type(staging.definition_json, '$.media') = 'array' THEN json_extract(staging.definition_json, '$.media') ELSE '[]' END)
        = json(CASE WHEN json_type(v.definition_json, '$.media') = 'array' THEN json_extract(v.definition_json, '$.media') ELSE '[]' END)
)
INSERT INTO attachments (
    attachment_id, vm_id, kind, provider_ref, requested_state, observed_state,
    resource_version
)
SELECT
    json_extract(item.value, '$.attachment_id'),
    exact.vm_id,
    'media',
    json_extract(item.value, '$.source_path'),
    'attached',
    'unknown',
    exact.resource_version
FROM exact_cleaned_staging_tombstones AS exact
JOIN json_each(exact.vm_definition_json, '$.media') AS item
WHERE typeof(json_extract(item.value, '$.attachment_id')) = 'text'
  AND typeof(json_extract(item.value, '$.source_path')) = 'text'
  AND NOT EXISTS (
      SELECT 1
      FROM attachments AS existing
      WHERE existing.vm_id = exact.vm_id
        AND existing.attachment_id = json_extract(item.value, '$.attachment_id')
  )
ORDER BY exact.migration_id, exact.vm_id, item.key;
