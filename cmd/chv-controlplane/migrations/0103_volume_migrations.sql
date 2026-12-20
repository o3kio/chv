-- cluster-1.0 E08 (nfs-shared-storage-spec §5.7): durable journal for the
-- offline local→nfs volume copy.
--
-- One row per `MigrateVolume` operation. The row is written in the same
-- `BEGIN IMMEDIATE` transaction as the operation and carries exactly the
-- facts the control plane owns: the immutable volume id, the copying node,
-- the accepted export identity, the caller's expected generation, the two
-- node-attested digests, and the absolute temp/final locators the agent
-- reported. The control plane never composes a path (D-E08-10).
--
-- `phase` is `pending`, `copying`, `verifying`, `committing`, `completed`,
-- `failed`, or `rolled_back`. Only a terminal row may be followed by another
-- migration for the same volume; the partial unique index is the durable
-- "one non-terminal copy per volume" guard, so two accepted requests cannot
-- both reach the agent even if an accept-time read raced.
CREATE TABLE volume_migrations (
    operation_id TEXT PRIMARY KEY,
    volume_id TEXT NOT NULL REFERENCES volumes (volume_id) ON DELETE CASCADE,
    node_id TEXT NOT NULL,
    source_class TEXT NOT NULL,
    target_class TEXT NOT NULL,
    expected_generation INTEGER NOT NULL,
    capacity_bytes INTEGER NOT NULL,
    phase TEXT NOT NULL,
    bytes_copied INTEGER NOT NULL DEFAULT 0,
    total_bytes INTEGER NOT NULL DEFAULT 0,
    source_digest TEXT,
    dest_digest TEXT,
    temp_locator TEXT,
    final_locator TEXT,
    nfs_mount_path TEXT NOT NULL,
    nfs_fsid TEXT NOT NULL,
    -- E07 portable export linkage resolved at accept: the registry export_id
    -- and its canonical (server, export_path) identity. The swap writes the
    -- same export_ref onto `volumes` so the committed volume can be placed on
    -- another node holding that canonical export. No dataset/fsid lineage is
    -- invented; start re-resolves the registry and compares the observed
    -- mount identity.
    export_ref TEXT NOT NULL,
    export_identity TEXT NOT NULL,
    lease_epoch INTEGER,
    error_code TEXT,
    error_message TEXT,
    requested_by TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    completed_at TEXT,
    -- NULL until stord confirms the temp is gone (or it never existed).
    temp_destroyed_at TEXT
);

CREATE UNIQUE INDEX volume_migrations_one_active_idx
    ON volume_migrations (volume_id)
    WHERE phase NOT IN ('completed', 'failed', 'rolled_back');

CREATE INDEX volume_migrations_volume_idx
    ON volume_migrations (volume_id, created_at DESC);

CREATE INDEX volume_migrations_active_phase_idx
    ON volume_migrations (phase, updated_at);
