-- #792: a VM whose DeleteVm operation reached terminal `Succeeded` is an
-- internal idempotency/audit tombstone. The physical `vms` row is retained
-- (delete retries replay against it; operation history stays anchored), but
-- every operator-visible read must treat it as gone.
--
-- `live_vms` is the single source of truth for the "delete succeeded"
-- predicate. Do not copy the predicate into individual queries; select from
-- this view instead. A DeleteVm that is still in flight (`Accepted`/
-- `Running`/`RetryPending`) or that terminally `Failed` is deliberately NOT
-- excluded: an in-flight delete stays visible as `Deleting`, and a failed
-- delete must remain visible as `Failed` so the operator can retry.
--
-- NOTE: SQLite freezes a view's column list at creation. If a future
-- migration adds a column to `vms`, recreate this view in that migration so
-- `SELECT v.*` exposes it.
CREATE VIEW IF NOT EXISTS live_vms AS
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
