-- #887: a volume whose DeleteVolume operation reached terminal `Succeeded`
-- is an internal idempotency/audit tombstone. The physical `volumes` row is
-- retained (a direct API replay of the original payload targets it; task
-- history stays anchored), but every operator-visible read must treat it as
-- gone.
--
-- `live_volumes` is the single source of truth for the volume
-- "delete succeeded" predicate, mirroring `live_vms` (0072). Do not copy the
-- predicate into individual queries; select from this view instead. A
-- DeleteVolume that is still in flight (`Accepted`/`Running`/`RetryPending`)
-- or that terminally `Failed` is deliberately NOT excluded: an in-flight
-- delete stays visible as `Deleting`, and a failed delete must remain
-- visible so the operator can inspect and remediate it. Only a direct API
-- request repeating the original expected_generation replays the recorded
-- terminal outcome; a CLI rerun re-reads the bumped generation (409 after
-- failure, 404 after success) and does not dispatch again (an explicit retry
-- path remains tracked in #522).
--
-- NOTE: SQLite freezes a view's column list at creation. If a future
-- migration adds a column to `volumes`, recreate this view in that migration
-- so `SELECT v.*` exposes it.
CREATE VIEW IF NOT EXISTS live_volumes AS
SELECT v.*
FROM volumes v
WHERE NOT EXISTS (
    SELECT 1
    FROM operations o
    WHERE o.resource_kind = 'volume'
      AND o.resource_id = v.volume_id
      AND o.operation_type = 'DeleteVolume'
      AND o.status = 'Succeeded'
);
