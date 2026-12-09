-- cluster-1.0 E02: durable node removal and membership base.
--
-- `removed_at IS NOT NULL` is the single tombstone predicate. Every
-- operator-visible node read and every placement/dispatch gate excludes
-- tombstones; a removed node id is never resurrected (ADR-030 §3).
--
-- `membership_state` stores the durable membership base only
-- (`enrolled | active | cordoned | maintenance | removed`). `suspect` and
-- `unreachable` stay a read-time projection of the D-CL3 heartbeat timeline
-- until E12 owns persisted liveness membership.
ALTER TABLE nodes ADD COLUMN removed_at TEXT;
ALTER TABLE nodes ADD COLUMN removed_by TEXT;
ALTER TABLE nodes ADD COLUMN removed_reason TEXT;
ALTER TABLE nodes ADD COLUMN membership_state TEXT NOT NULL DEFAULT 'enrolled';

CREATE INDEX IF NOT EXISTS nodes_removed_at_idx ON nodes (removed_at);

-- Backfill the durable base for nodes enrolled before this column existed.
-- `enrolled` is only correct for a fresh bootstrap; an existing row has
-- already been observed and is an active member.
UPDATE nodes
SET membership_state = 'active'
WHERE membership_state = 'enrolled'
  AND removed_at IS NULL;
