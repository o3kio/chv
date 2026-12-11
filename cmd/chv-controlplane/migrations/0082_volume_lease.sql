-- E07.3/E07.4: durable single-writer volume lease authority (D-CL1).
--
-- The control-plane database is the only arbiter for a volume write lease
-- (D-CL1 "Authority"). One row is committed per grant; a row is *live* while
-- `released_unix_ms` IS NULL. The partial unique index below makes at most one
-- live row per volume. A live row may additionally carry a
-- `handoff_prepared` destination ticket: the source keeps write authority at
-- `epoch` and the destination's ticket at `handoff_epoch` confers no write and
-- no guest-execution authority.
--
-- Epochs are per volume, monotonic, and never reused. Allocation is
-- `max(epoch, handoff_epoch) + 1` over ALL rows for the volume (released rows
-- included), so neither a released grant nor an aborted handoff ticket can be
-- reissued. `handoff_released_unix_ms` distinguishes a live ticket from one
-- that was aborted; the destination/epoch columns are retained for the
-- idempotent replay path and for audit.
--
-- Delete behaviour:
--   * `volume_id` -> `volumes` ON DELETE CASCADE. A volume delete does not
--     remove the `volumes` row (it tombstones `volume_desired_state` and lets
--     the destroy reclaim the backing store), so this cascade applies only to
--     a future hard delete/cleanup of a volume row, which then discards that
--     volume's lease history with the row. The destroy itself is gated on this
--     table where it happens: the BFF accept route and the CP dispatch refuse
--     a live unexpired `held` lease (and `fenced`/`suspect`/handoff rows
--     regardless of expiry) per the storage-profile contract §4 rule 10, and
--     the agent refuses `destroy_volume` unless its own release is confirmed.
--   * `owner_node_id` / `handoff_destination_node_id` -> `nodes` ON DELETE
--     RESTRICT. Node removal is a tombstone UPDATE, not a hard delete, so
--     authority history must never lose the node that held it. A future
--     hard-delete tool must reconcile lease history first.
--
-- `fenced` has no transition producer yet; the columns exist so the store
-- can refuse every grant/renew/release and a later operator reconciliation
-- slice can set them without another migration. `suspect` is produced by the
-- violation-report path (`ReportVolumeLeaseViolation`, migration 0083): a live
-- row moves to `suspect` and records `violation_reason` when a holder reports
-- that it could not fence its writers.

CREATE TABLE IF NOT EXISTS volume_lease (
    lease_id INTEGER PRIMARY KEY AUTOINCREMENT,
    volume_id TEXT NOT NULL REFERENCES volumes (volume_id) ON DELETE CASCADE,
    owner_node_id TEXT NOT NULL REFERENCES nodes (node_id) ON DELETE RESTRICT,
    epoch INTEGER NOT NULL CHECK (epoch >= 1),
    state TEXT NOT NULL CHECK (
        state IN ('held', 'handoff_prepared', 'handoff_active', 'fenced', 'suspect')
    ),
    operation_id TEXT NOT NULL,
    purpose TEXT NOT NULL CHECK (purpose IN ('write', 'handoff_prepare')),
    acquired_unix_ms INTEGER NOT NULL,
    renewed_unix_ms INTEGER NOT NULL,
    expires_unix_ms INTEGER NOT NULL,
    released_unix_ms INTEGER,
    release_reason TEXT,
    handoff_destination_node_id TEXT REFERENCES nodes (node_id) ON DELETE RESTRICT,
    handoff_epoch INTEGER CHECK (handoff_epoch IS NULL OR handoff_epoch >= 1),
    handoff_prepared_unix_ms INTEGER,
    handoff_released_unix_ms INTEGER,
    handoff_release_reason TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    CHECK (
        state <> 'handoff_prepared'
        OR (
            handoff_destination_node_id IS NOT NULL
            AND handoff_epoch IS NOT NULL
            AND handoff_released_unix_ms IS NULL
        )
    )
);

-- One authoritative live claim per volume. A prepared handoff rides on the
-- same row, so this index is still exactly one row.
CREATE UNIQUE INDEX IF NOT EXISTS volume_lease_live_volume_idx
    ON volume_lease (volume_id)
    WHERE released_unix_ms IS NULL;

-- Defense in depth: even a bug in epoch allocation cannot reissue an epoch.
CREATE UNIQUE INDEX IF NOT EXISTS volume_lease_volume_epoch_idx
    ON volume_lease (volume_id, epoch);

CREATE INDEX IF NOT EXISTS volume_lease_volume_epoch_history_idx
    ON volume_lease (volume_id, epoch DESC);
