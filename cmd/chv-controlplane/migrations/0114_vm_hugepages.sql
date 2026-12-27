-- #1256 slice 2: explicit per-VM hugepage size policy and node hugepage inventory.
--
-- Additive only. `hv_memory_hugepage_size_bytes` is nullable; NULL keeps the
-- historical legacy boolean-only/absent hugepage policy byte-compatible.
-- `node_hugepage_inventory` / `node_hugepage_pools` persist a strict host
-- probe result per live node; absent/non-OK reports withdraw the rows.
ALTER TABLE vms ADD COLUMN hv_memory_hugepage_size_bytes INTEGER
    CHECK (hv_memory_hugepage_size_bytes IS NULL OR hv_memory_hugepage_size_bytes > 0);

CREATE TABLE node_hugepage_inventory (
    node_id TEXT PRIMARY KEY REFERENCES nodes(node_id) ON DELETE CASCADE,
    default_page_size_bytes INTEGER NOT NULL CHECK (default_page_size_bytes >= 0),
    probed_unix_ms INTEGER NOT NULL,
    status TEXT NOT NULL,
    detail TEXT,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
);

CREATE TABLE node_hugepage_pools (
    node_id TEXT NOT NULL REFERENCES node_hugepage_inventory(node_id) ON DELETE CASCADE,
    page_size_bytes INTEGER NOT NULL CHECK (page_size_bytes > 0),
    total_pages INTEGER NOT NULL CHECK (total_pages >= 0),
    free_pages INTEGER NOT NULL CHECK (free_pages >= 0),
    reserved_pages INTEGER NOT NULL CHECK (reserved_pages >= 0),
    surplus_pages INTEGER NOT NULL CHECK (surplus_pages >= 0),
    PRIMARY KEY (node_id, page_size_bytes)
);
