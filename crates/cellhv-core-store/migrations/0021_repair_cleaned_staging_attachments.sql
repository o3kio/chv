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
-- destination staging tombstones:
--   * `migration_destination_staging.state = 'cleaned'`;
--   * the staging row and VM row share identity and cleaned version;
--   * the VM row is soft-deleted (`deleted_at IS NOT NULL`);
--   * `definition_json` has matching identity/version and array-valued
--     storage/network/media attachment lists (absent media is treated as an
--     empty list for pre-0020 JSON);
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

INSERT INTO attachments (
    attachment_id, vm_id, kind, provider_ref, requested_state, observed_state,
    resource_version
)
SELECT
    json_extract(item.value, '$.attachment_id'),
    v.vm_id,
    'storage',
    json_extract(item.value, '$.storage_ref'),
    'attached',
    'unknown',
    v.resource_version
FROM migration_destination_staging AS staging
JOIN vms AS v ON v.vm_id = staging.vm_id
JOIN json_each(v.definition_json, '$.storage') AS item
WHERE staging.state = 'cleaned'
  AND v.deleted_at IS NOT NULL
  AND staging.cleaned_vm_version = v.resource_version
  AND json_extract(v.definition_json, '$.id') = v.vm_id
  AND json_extract(v.definition_json, '$.resource_version') = staging.cleaned_vm_version
  AND json_type(v.definition_json, '$.storage') = 'array'
  AND json_type(v.definition_json, '$.networks') = 'array'
  AND (
      json_type(v.definition_json, '$.media') IS NULL
      OR json_type(v.definition_json, '$.media') = 'array'
  )
  AND typeof(json_extract(item.value, '$.attachment_id')) = 'text'
  AND typeof(json_extract(item.value, '$.storage_ref')) = 'text'
  AND NOT EXISTS (
      SELECT 1
      FROM attachments AS existing
      WHERE existing.vm_id = v.vm_id
        AND existing.attachment_id = json_extract(item.value, '$.attachment_id')
  )
ORDER BY staging.migration_id, staging.vm_id, item.key;

INSERT INTO attachments (
    attachment_id, vm_id, kind, provider_ref, requested_state, observed_state,
    resource_version
)
SELECT
    json_extract(item.value, '$.attachment_id'),
    v.vm_id,
    'network',
    json_extract(item.value, '$.network_ref'),
    'attached',
    'unknown',
    v.resource_version
FROM migration_destination_staging AS staging
JOIN vms AS v ON v.vm_id = staging.vm_id
JOIN json_each(v.definition_json, '$.networks') AS item
WHERE staging.state = 'cleaned'
  AND v.deleted_at IS NOT NULL
  AND staging.cleaned_vm_version = v.resource_version
  AND json_extract(v.definition_json, '$.id') = v.vm_id
  AND json_extract(v.definition_json, '$.resource_version') = staging.cleaned_vm_version
  AND json_type(v.definition_json, '$.storage') = 'array'
  AND json_type(v.definition_json, '$.networks') = 'array'
  AND (
      json_type(v.definition_json, '$.media') IS NULL
      OR json_type(v.definition_json, '$.media') = 'array'
  )
  AND typeof(json_extract(item.value, '$.attachment_id')) = 'text'
  AND typeof(json_extract(item.value, '$.network_ref')) = 'text'
  AND NOT EXISTS (
      SELECT 1
      FROM attachments AS existing
      WHERE existing.vm_id = v.vm_id
        AND existing.attachment_id = json_extract(item.value, '$.attachment_id')
  )
ORDER BY staging.migration_id, staging.vm_id, item.key;

INSERT INTO attachments (
    attachment_id, vm_id, kind, provider_ref, requested_state, observed_state,
    resource_version
)
SELECT
    json_extract(item.value, '$.attachment_id'),
    v.vm_id,
    'media',
    json_extract(item.value, '$.source_path'),
    'attached',
    'unknown',
    v.resource_version
FROM migration_destination_staging AS staging
JOIN vms AS v ON v.vm_id = staging.vm_id
JOIN json_each(v.definition_json, '$.media') AS item
WHERE staging.state = 'cleaned'
  AND v.deleted_at IS NOT NULL
  AND staging.cleaned_vm_version = v.resource_version
  AND json_extract(v.definition_json, '$.id') = v.vm_id
  AND json_extract(v.definition_json, '$.resource_version') = staging.cleaned_vm_version
  AND json_type(v.definition_json, '$.storage') = 'array'
  AND json_type(v.definition_json, '$.networks') = 'array'
  AND (
      json_type(v.definition_json, '$.media') IS NULL
      OR json_type(v.definition_json, '$.media') = 'array'
  )
  AND typeof(json_extract(item.value, '$.attachment_id')) = 'text'
  AND typeof(json_extract(item.value, '$.source_path')) = 'text'
  AND NOT EXISTS (
      SELECT 1
      FROM attachments AS existing
      WHERE existing.vm_id = v.vm_id
        AND existing.attachment_id = json_extract(item.value, '$.attachment_id')
  )
ORDER BY staging.migration_id, staging.vm_id, item.key;
