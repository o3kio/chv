-- #1258: per-volume disk I/O QoS (Cloud Hypervisor token-bucket rate limiter).
--
-- Additive only. All four columns are nullable; NULL on every column means no
-- QoS is configured and preserves the historical carrier/runtime payloads
-- byte-for-byte. Rates are per second, bursts are optional one-time token
-- allowances. Application validation enforces positive values and that a burst
-- is accompanied by its matching sustained rate; the per-column CHECKs are the
-- last-line schema guard for the unsigned domain the runtime converts.
ALTER TABLE volumes ADD COLUMN max_bytes_per_sec INTEGER
    CHECK (max_bytes_per_sec IS NULL OR max_bytes_per_sec > 0);
ALTER TABLE volumes ADD COLUMN max_iops INTEGER
    CHECK (max_iops IS NULL OR max_iops > 0);
ALTER TABLE volumes ADD COLUMN max_bytes_burst INTEGER
    CHECK (max_bytes_burst IS NULL OR max_bytes_burst > 0);
ALTER TABLE volumes ADD COLUMN max_iops_burst INTEGER
    CHECK (max_iops_burst IS NULL OR max_iops_burst > 0);

-- SQLite freezes a view's column list at creation. `volumes` gained columns,
-- so recreate the operator-visible live view (same pattern as 0101).
DROP VIEW IF EXISTS live_volumes;
CREATE VIEW live_volumes AS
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
