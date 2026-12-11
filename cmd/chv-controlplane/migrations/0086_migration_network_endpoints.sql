-- cluster-1.0 E09 / ADR-033 D-CL7: the migration-network proof's inputs.
--
-- `node_migration_endpoints` is the node's reported `[migration]
-- advertise_address`: the only address the agent's memory-migration receiver
-- binds and reports. An absent row means the node has not reported one, and
-- every shared-storage migration involving it is refused with
-- `MIGRATION_NETWORK_UNISOLATED` (fail closed; there is no default).
--
-- The table mirrors `node_nfs_mounts`: one row per node, removed in the same
-- transaction as a node tombstone so a removed node cannot keep
-- eligible-looking facts. `validated_unix_ms` is the agent's report clock and
-- freshness is derived by the caller against the E05 45 s inventory bound.
CREATE TABLE IF NOT EXISTS node_migration_endpoints (
    node_id TEXT PRIMARY KEY REFERENCES nodes (node_id) ON DELETE CASCADE,
    advertise_address TEXT NOT NULL,
    validated_unix_ms INTEGER NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
);

-- E09 §9.1/§9.2: the control plane may only prove "send_migration has not been
-- invoked" *before* it dispatches the source RPC. Once the source `MigrateVm`
-- dispatch is on the wire the agent may invoke CH send at any instant, so the
-- durable marker is written immediately before that dispatch. Recovery and the
-- reaper use it to refuse every automatic rollback/source resume after that
-- point; `cutover_at` remains the CP-observed successful-send instant.
ALTER TABLE migrations ADD COLUMN send_invoked_at TEXT;
