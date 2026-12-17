-- E07 / #893: portable NFS export registry and volume linkage.
--
-- `exports` is the admin-owned stable identity of an NFS export. A volume
-- opts into portable placement by recording `volumes.export_ref`; existing
-- volume rows stay NULL and keep the legacy per-node mount-path dispatch.
--
-- The registry stores the canonical NFS identity (`server`, `export_path`).
-- `mount_path` is informational only: different nodes may mount the same
-- export at different absolute paths, and the resolver must never require
-- those paths to be equal. The canonical pair is unique so two export refs
-- cannot silently claim the same server/export identity.
CREATE TABLE IF NOT EXISTS exports (
    export_id text PRIMARY KEY,
    server text NOT NULL,
    export_path text NOT NULL,
    mount_path text,
    nfs_version text,
    options text,
    uid integer,
    gid integer,
    overcommit_ratio real NOT NULL DEFAULT 1.0,
    enabled integer NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    updated_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    UNIQUE (server, export_path)
);

CREATE INDEX IF NOT EXISTS exports_enabled_idx
    ON exports (enabled, export_id);

-- Nullable, additive, and deliberately NOT backfilled. A NULL export_ref is
-- the legacy compatibility path: the dispatcher resolves the node's current
-- `node_nfs_mounts` row exactly as before. Only an explicit export_ref opts a
-- volume into registry-based resolution.
ALTER TABLE volumes ADD COLUMN export_ref text;

CREATE INDEX IF NOT EXISTS volumes_export_ref_idx
    ON volumes (export_ref);

-- SQLite freezes a view's column list at creation. `volumes` just gained
-- `export_ref`, so recreate the operator-visible live view (0088's note).
DROP VIEW IF EXISTS live_volumes;
CREATE VIEW live_volumes AS
SELECT v.*
FROM volumes v
WHERE NOT EXISTS (
    SELECT 1
    FROM operations o
    WHERE o.resource_kind = 'volume'
      AND o.resource_id = v.volume_id
      AND o.operation_type = 'DeleteVolume'
      AND o.status = 'Succeeded'
);