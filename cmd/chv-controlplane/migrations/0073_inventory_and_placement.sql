-- cluster-1.0 E05: durable placement records and anti-affinity groups.
--
-- `vms.node_id` remains the single recorded placement. The generation column
-- fences concurrent placement changes: a mutation carries the generation it
-- observed and only commits while the stored value still matches
-- (cluster-control-plane-spec §8.3, chv-cluster-api-v1 §3.6).
ALTER TABLE vms ADD COLUMN placement_generation integer NOT NULL DEFAULT 0;

-- One row per placement decision, persisted before dispatch. The candidate
-- list and inputs are audit evidence, not a second placement source.
CREATE TABLE IF NOT EXISTS placement_decisions (
    decision_id text PRIMARY KEY,
    vm_id text NOT NULL REFERENCES vms (vm_id) ON DELETE CASCADE,
    operation_id text NOT NULL,
    candidate_nodes_json text NOT NULL,
    chosen_node_id text NOT NULL,
    policy text NOT NULL,
    inputs_json text NOT NULL,
    decided_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
);

CREATE INDEX IF NOT EXISTS placement_decisions_vm_idx
    ON placement_decisions (vm_id, decided_at);

-- v1 supports hard enforcement only; the table shape leaves room for soft
-- later without changing the membership key.
CREATE TABLE IF NOT EXISTS anti_affinity_groups (
    group_id text PRIMARY KEY,
    name text NOT NULL,
    enforcement text NOT NULL DEFAULT 'hard'
        CHECK (enforcement IN ('hard', 'soft')),
    created_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
);

-- A VM is in at most one group in v1; multiple memberships make the
-- predicate ambiguous and are refused at the API boundary. `vm_id` is the
-- primary key, so the database enforces the invariant too.
CREATE TABLE IF NOT EXISTS anti_affinity_members (
    vm_id text PRIMARY KEY REFERENCES vms (vm_id) ON DELETE CASCADE,
    group_id text NOT NULL REFERENCES anti_affinity_groups (group_id) ON DELETE CASCADE,
    added_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
);

CREATE INDEX IF NOT EXISTS anti_affinity_members_group_idx
    ON anti_affinity_members (group_id);

-- SQLite freezes a view's column list at creation. `vms` gained a column
-- above, so recreate the shared delete-tombstone view (0072's note).
DROP VIEW IF EXISTS live_vms;
CREATE VIEW live_vms AS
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
