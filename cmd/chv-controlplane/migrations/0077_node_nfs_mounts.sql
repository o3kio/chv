-- E07.1b: operator-provided NFS mount facts per node (ADR-031 §1.1).
--
-- One row per node; absent row = the node does not offer the interim `nfs`
-- class or has not reported probe facts. `status` is the store's typed
-- NfsMountStatus spelling; `validated_unix_ms` is the agent probe time and
-- freshness is derived by the caller against the E05 45 s inventory bound.
--
-- FK ON DELETE CASCADE only covers a hard delete of the node row, which
-- node removal does not perform today (removal tombstones with UPDATE).
-- `NodeRepository::tombstone_node` therefore deletes the node's facts row
-- explicitly in the same transaction, so a removed node never keeps
-- eligible-looking storage facts.

CREATE TABLE IF NOT EXISTS node_nfs_mounts (
    node_id TEXT PRIMARY KEY REFERENCES nodes (node_id) ON DELETE CASCADE,
    mount_path TEXT NOT NULL,
    export_source TEXT NOT NULL,
    fsid TEXT NOT NULL,
    fstype TEXT NOT NULL,
    version TEXT NOT NULL,
    options TEXT,
    writable INTEGER NOT NULL,
    sparse_capable INTEGER NOT NULL,
    uid INTEGER,
    gid INTEGER,
    capacity_bytes INTEGER NOT NULL,
    available_bytes INTEGER NOT NULL,
    validated_unix_ms INTEGER NOT NULL,
    status TEXT NOT NULL,
    detail TEXT,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
);
