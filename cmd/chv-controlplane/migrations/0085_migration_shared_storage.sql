-- cluster-1.0 E09 / ADR-033: durable shared-storage migration bookkeeping.
--
-- Additive only. Every existing row predates shared-storage mode, so `mode`
-- backfills to the legacy `local_precopy` and every shared-only column stays
-- NULL (or 0 for the NOT NULL clock-verification flag). A reader that does
-- not know about these columns keeps seeing the same legacy migration.
--
-- `cutover_at` is the CP-observed successful `send_migration` instant;
-- `blackout_guest_ms` is the guest-probe blackout (NULL until measured), and
-- `blackout_clock_verified` records whether host clocks were verified before
-- the interval was trusted. `preflight_report_json` snapshots the pass/fail
-- evidence, and `intent_recorded_at` proves the durable intent write preceded
-- the source `send_migration`.
ALTER TABLE migrations ADD COLUMN mode TEXT NOT NULL DEFAULT 'local_precopy';
ALTER TABLE migrations ADD COLUMN cutover_at TEXT;
ALTER TABLE migrations ADD COLUMN blackout_guest_ms INTEGER;
ALTER TABLE migrations ADD COLUMN blackout_clock_verified INTEGER NOT NULL DEFAULT 0;
ALTER TABLE migrations ADD COLUMN preflight_report_json TEXT;
ALTER TABLE migrations ADD COLUMN intent_recorded_at TEXT;
