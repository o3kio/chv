-- P7-5 (#871/#1050): durable Core-managed shared-storage migration
-- orchestration lane, fences, role operation links, observation markers, and
-- cancellation/cleanup state.
--
-- Additive only. Every pre-existing row defaults to the legacy lane with NULL
-- Core fences and leaves all legacy behavior untouched. Core rows are created
-- with the complete fence set and the lane/fences are immutable for the life of
-- the row. Retry, replay, and restart reuse the persisted Core row/fences; Core
-- rows are never deleted/recreated and never fall back to the legacy lane.
ALTER TABLE migrations ADD COLUMN migration_lane TEXT NOT NULL DEFAULT 'legacy'
    CHECK (migration_lane IN ('legacy', 'core'));

ALTER TABLE migrations ADD COLUMN source_expected_vm_version INTEGER
    CHECK (source_expected_vm_version IS NULL OR source_expected_vm_version > 0);
ALTER TABLE migrations ADD COLUMN destination_expected_vm_version INTEGER
    CHECK (destination_expected_vm_version IS NULL OR destination_expected_vm_version > 0);
ALTER TABLE migrations ADD COLUMN core_placement_generation INTEGER
    CHECK (core_placement_generation IS NULL OR core_placement_generation > 0);
ALTER TABLE migrations ADD COLUMN core_handoff_epoch INTEGER
    CHECK (core_handoff_epoch IS NULL OR core_handoff_epoch > 0);

-- Deterministic Core role/cancel operation identities persisted at creation.
ALTER TABLE migrations ADD COLUMN source_core_operation_id TEXT
    CHECK (source_core_operation_id IS NULL OR length(source_core_operation_id) > 0);
ALTER TABLE migrations ADD COLUMN destination_core_operation_id TEXT
    CHECK (destination_core_operation_id IS NULL OR length(destination_core_operation_id) > 0);
ALTER TABLE migrations ADD COLUMN cancel_source_core_operation_id TEXT
    CHECK (cancel_source_core_operation_id IS NULL OR length(cancel_source_core_operation_id) > 0);
ALTER TABLE migrations ADD COLUMN cancel_destination_core_operation_id TEXT
    CHECK (cancel_destination_core_operation_id IS NULL OR
           length(cancel_destination_core_operation_id) > 0);

-- Durable CP observation markers. They record server-observed Core proof, not
-- caller intent; ambiguity never synthesizes a marker.
ALTER TABLE migrations ADD COLUMN source_observed_at_ms INTEGER
    CHECK (source_observed_at_ms IS NULL OR source_observed_at_ms > 0);
ALTER TABLE migrations ADD COLUMN destination_observed_at_ms INTEGER
    CHECK (destination_observed_at_ms IS NULL OR destination_observed_at_ms > 0);
ALTER TABLE migrations ADD COLUMN destination_receiver_ready_at TEXT;
ALTER TABLE migrations ADD COLUMN destination_activation_observed_at TEXT;
ALTER TABLE migrations ADD COLUMN destination_promoted_at TEXT;

-- Owner-scoped cleanup bookkeeping (pre-send only) and cancellation state.
ALTER TABLE migrations ADD COLUMN core_cleanup_pending INTEGER NOT NULL DEFAULT 0
    CHECK (core_cleanup_pending IN (0, 1));
ALTER TABLE migrations ADD COLUMN core_cleanup_error TEXT;
ALTER TABLE migrations ADD COLUMN core_cancel_state TEXT NOT NULL DEFAULT 'none'
    CHECK (core_cancel_state IN ('none', 'requested', 'confirmed', 'blocked', 'needs_attention'));

-- Enforce the complete Core fence contract on Core rows at the final ADD so
-- every fence column already exists in the table expression.
ALTER TABLE migrations ADD COLUMN core_cancel_observed_at TEXT
    CHECK (
        migration_lane = 'legacy'
        OR (
            mode = 'shared_storage_memory'
            AND source_expected_vm_version IS NOT NULL
            AND destination_expected_vm_version IS NOT NULL
            AND core_placement_generation IS NOT NULL
            AND core_handoff_epoch IS NOT NULL
            AND source_core_operation_id IS NOT NULL
            AND destination_core_operation_id IS NOT NULL
        )
    );

CREATE INDEX idx_migrations_core_cleanup_pending
    ON migrations(core_cleanup_pending)
    WHERE core_cleanup_pending = 1;
CREATE INDEX idx_migrations_core_cancel_pending
    ON migrations(core_cancel_state)
    WHERE core_cancel_state IN ('requested', 'blocked', 'needs_attention');

-- The selected lane and Core fences are written once at creation and are
-- immutable across retry/replay/restart.
CREATE TRIGGER trg_migrations_core_fences_immutable
BEFORE UPDATE OF
    migration_lane,
    source_expected_vm_version,
    destination_expected_vm_version,
    core_placement_generation,
    core_handoff_epoch,
    source_core_operation_id,
    destination_core_operation_id,
    cancel_source_core_operation_id,
    cancel_destination_core_operation_id,
    source_observed_at_ms,
    destination_observed_at_ms,
    preflight_report_json
ON migrations
WHEN
    OLD.migration_lane IS NOT NEW.migration_lane
    OR OLD.source_expected_vm_version IS NOT NEW.source_expected_vm_version
    OR OLD.destination_expected_vm_version IS NOT NEW.destination_expected_vm_version
    OR OLD.core_placement_generation IS NOT NEW.core_placement_generation
    OR OLD.core_handoff_epoch IS NOT NEW.core_handoff_epoch
    OR OLD.source_core_operation_id IS NOT NEW.source_core_operation_id
    OR OLD.destination_core_operation_id IS NOT NEW.destination_core_operation_id
    OR OLD.cancel_source_core_operation_id IS NOT NEW.cancel_source_core_operation_id
    OR OLD.cancel_destination_core_operation_id IS NOT NEW.cancel_destination_core_operation_id
    OR OLD.source_observed_at_ms IS NOT NEW.source_observed_at_ms
    OR OLD.destination_observed_at_ms IS NOT NEW.destination_observed_at_ms
    OR OLD.preflight_report_json IS NOT NEW.preflight_report_json
BEGIN
    SELECT RAISE(ABORT, 'MIGRATION_CORE_FENCE_IMMUTABLE');
END;
