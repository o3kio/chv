-- #1202: operator-managed VM metadata beyond display_name.
-- `description` is optional bounded text; `labels` is a JSON object of
-- bounded string key/value pairs. Both are validated at the BFF/Core
-- boundaries; the projection preserves them across agent reconciliation.
ALTER TABLE vms ADD COLUMN description TEXT;
ALTER TABLE vms ADD COLUMN labels TEXT NOT NULL DEFAULT '{}';

-- SQLite freezes a view's column list at creation. `vms` gained columns
-- above, so recreate the shared delete-tombstone view (0072's note).
DROP VIEW IF EXISTS live_vms;
CREATE VIEW live_vms AS
SELECT v.*
FROM vms v
WHERE NOT EXISTS (
    SELECT 1
    FROM operations o
    WHERE o.resource_kind = 'vm'
      AND o.resource_id = v.vm_id
      AND o.operation_type = 'DeleteVm'
      AND o.status = 'Succeeded'
);
