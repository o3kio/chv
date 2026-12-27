-- #1253: durable snapshot-row lifecycle linkage and bounded failure metadata.
--
-- Additive only. Existing (including legacy) rows keep NULL operation_id and
-- NULL error metadata, preserving historical rows untouched. The nullable
-- operation_id records the exact accepted SnapshotVm operation/task for one
-- snapshot attempt so reconciliation never guesses by vm_id/type alone.
ALTER TABLE vm_snapshots ADD COLUMN operation_id TEXT;

ALTER TABLE vm_snapshots ADD COLUMN error_code TEXT CHECK (
    error_code IS NULL
    OR (length(error_code) > 0 AND length(error_code) <= 128)
);

ALTER TABLE vm_snapshots ADD COLUMN error_message TEXT CHECK (
    error_message IS NULL
    OR (length(error_message) > 0 AND length(error_message) <= 1024)
);

CREATE INDEX IF NOT EXISTS idx_vm_snapshots_operation
    ON vm_snapshots(operation_id);
