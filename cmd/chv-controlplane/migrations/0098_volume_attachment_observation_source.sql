-- #1081: preserve attachment evidence per reporting node.
--
-- volume_observed_state is a single scalar row per volume. Its
-- observed_generation is the volume-wide monotonic generation, so a report
-- from a node that does not host the attached VM can advance the row while
-- knowing nothing about a cross-node attachment. In particular, a home-node
-- resize reports Available and used to erase the VM node's Attached identity;
-- the VM node's older (but still attachment-relevant) report was then rejected
-- by the volume-row generation guard.
--
-- Keep the attachment claim from each reporting node separately. The scalar
-- volume_observed_state row remains the compatibility projection; consumers
-- that must reason about one VM's attachment use this source-specific
-- evidence and its source-local generation. A source row is upserted
-- monotonically, so a late report cannot resurrect a cleared attachment on
-- that node. The volume row's generation guard is intentionally independent.
--
-- Additive: volumes with no source rows keep the legacy scalar behavior.

CREATE TABLE IF NOT EXISTS volume_attachment_observed_state (
    volume_id text NOT NULL REFERENCES volumes (volume_id) ON DELETE CASCADE,
    source_node_id text NOT NULL REFERENCES nodes (node_id) ON DELETE CASCADE,
    observed_generation integer NOT NULL,
    runtime_status text NOT NULL,
    attached_vm_id text REFERENCES vms (vm_id) ON DELETE CASCADE,
    observed_unix_ms integer NOT NULL DEFAULT 0,
    observed_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    updated_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    PRIMARY KEY (volume_id, source_node_id)
);

CREATE INDEX IF NOT EXISTS volume_attachment_observed_state_vm_idx
    ON volume_attachment_observed_state (attached_vm_id);
CREATE INDEX IF NOT EXISTS volume_attachment_observed_state_volume_generation_idx
    ON volume_attachment_observed_state (volume_id, observed_generation DESC);

-- Preserve the pre-source scalar row as a legacy fallback baseline.
--
-- The scalar row predates source-aware telemetry and may be the only evidence
-- of an embedded/pre-journal attachment. Once any source row exists, the
-- scalar row becomes a compatibility projection and can no longer serve as
-- that baseline by itself. Copy it into dedicated columns before the first
-- source report can overwrite it. The source-aware write path also captures
-- these columns lazily for rows created after this migration; the runtime
-- capture is guarded so a source-derived projection is never mistaken for
-- legacy evidence.
ALTER TABLE volume_observed_state ADD COLUMN legacy_observed_generation integer;
ALTER TABLE volume_observed_state ADD COLUMN legacy_runtime_status text;
-- The legacy baseline names a VM but must not share that VM's lifetime:
-- deleting/tombstoning a VM must not delete the volume's observed row (and
-- hard VM cleanup should only clear the optional identity).
ALTER TABLE volume_observed_state
    ADD COLUMN legacy_attached_vm_id text REFERENCES vms (vm_id) ON DELETE SET NULL;

UPDATE volume_observed_state
SET legacy_observed_generation = observed_generation,
    legacy_runtime_status = runtime_status,
    legacy_attached_vm_id = attached_vm_id;

-- Durable per-VM proof that a successful detach/delete already consumed the
-- attachment evidence at or below a generation. A source report newer than
-- this fence is a genuine re-attach; an older one is stale and must not
-- resurrect the detached VM. The vm_id intentionally has no FK: the
-- retirement must survive VM tombstones and any later hard cleanup.
--
-- source_node_id is the most recently attributed node whose identity-less
-- (old-agent) source report the retired VM could own. The parent row keeps the
-- per-(volume_id, vm_id) generation fence; the child table below retains every
-- source node across moves so a later retirement on another node cannot make
-- an earlier node's identity-less evidence live again.
CREATE TABLE IF NOT EXISTS volume_attachment_retirement (
    volume_id text NOT NULL REFERENCES volumes (volume_id) ON DELETE CASCADE,
    vm_id text NOT NULL,
    retired_through_generation integer NOT NULL,
    source_node_id text,
    operation_id text,
    retired_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    updated_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    PRIMARY KEY (volume_id, vm_id)
);

CREATE INDEX IF NOT EXISTS volume_attachment_retirement_vm_idx
    ON volume_attachment_retirement (vm_id, volume_id);

-- Durable source-node attribution history for one retirement fence. A VM can
-- detach on node A, move, re-attach, and detach on node B. The parent
-- retirement generation is deliberately per VM, but source attribution is
-- per source node: retaining only the latest node would leave A's old-agent
-- Attached/NULL row looking live to unrelated VMs still placed there.
--
-- vm_id intentionally has no FK, matching the parent retirement: attribution
-- must outlive VM tombstones and hard cleanup. The only FK is to the parent
-- retirement so volume deletion still cascades both records.
CREATE TABLE IF NOT EXISTS volume_attachment_retirement_source (
    volume_id text NOT NULL,
    vm_id text NOT NULL,
    source_node_id text NOT NULL,
    retired_through_generation integer NOT NULL,
    operation_id text,
    retired_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    updated_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    PRIMARY KEY (volume_id, vm_id, source_node_id),
    FOREIGN KEY (volume_id, vm_id) REFERENCES volume_attachment_retirement (volume_id, vm_id)
        ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS volume_attachment_retirement_source_node_idx
    ON volume_attachment_retirement_source (volume_id, source_node_id);

-- Preserve attribution if this migration is staged onto a database that
-- already has retirement rows.
INSERT OR IGNORE INTO volume_attachment_retirement_source (
    volume_id, vm_id, source_node_id, retired_through_generation,
    operation_id, retired_at, updated_at
)
SELECT volume_id, vm_id, source_node_id, retired_through_generation,
       operation_id, retired_at, updated_at
FROM volume_attachment_retirement
WHERE source_node_id IS NOT NULL;
