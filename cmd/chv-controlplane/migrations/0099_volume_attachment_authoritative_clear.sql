-- #1081: retain per-VM authoritative attachment clears.
--
-- A source row is evidence, not permanent storage. Node cleanup may remove
-- the row after it has already superseded a legacy scalar or fenced older
-- journal/desired evidence. Without a durable clear, deleting that row makes
-- the older evidence look live again during global survivor reconstruction.
--
-- Keep the highest non-Attached generation reported by each VM's own
-- placement node. Journal, desired, or source evidence above this fence is a
-- genuine re-attach and reactivates the claim; evidence at or below it stays
-- cleared. Non-authoritative reports (for example a volume home node that
-- does not host the VM) never write this table.
--
-- vm_id intentionally follows the live VM row: a deleted/reused identity
-- must not inherit an old incarnation's clear. Volume deletion cascades both
-- the evidence and its clear fences.

CREATE TABLE IF NOT EXISTS volume_attachment_authoritative_clear (
    volume_id text NOT NULL REFERENCES volumes (volume_id) ON DELETE CASCADE,
    vm_id text NOT NULL REFERENCES vms (vm_id) ON DELETE CASCADE,
    cleared_through_generation integer NOT NULL,
    source_node_id text,
    updated_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    PRIMARY KEY (volume_id, vm_id)
);

CREATE INDEX IF NOT EXISTS volume_attachment_authoritative_clear_vm_idx
    ON volume_attachment_authoritative_clear (vm_id, volume_id);

-- Backfill clears that are already visible in source rows. The projection
-- write path keeps this current after the migration.
INSERT OR IGNORE INTO volume_attachment_authoritative_clear (
    volume_id, vm_id, cleared_through_generation, source_node_id
)
SELECT s.volume_id, v.vm_id, s.observed_generation, s.source_node_id
FROM volume_attachment_observed_state s
JOIN live_vms v
LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
WHERE LOWER(s.runtime_status) <> 'attached'
  AND COALESCE(vds.target_node_id, v.node_id) = s.source_node_id;