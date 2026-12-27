-- #1254: per-VM virtio-balloon / memory reclaim desired state.
--
-- Additive only. Every column is nullable; all NULL means no balloon device
-- is configured and preserves the historical carrier/runtime payloads
-- byte-for-byte. When configured, `balloon_enabled` is 1 and
-- `balloon_size_bytes` is a non-negative integer strictly less than the VM's
-- configured memory (application validation enforces the memory headroom;
-- the CHECKs below are the last-line schema guard for the unsigned/boolean
-- domain). `balloon_deflate_on_oom` and `balloon_free_page_reporting`
-- default to 1 when the device is enabled.
ALTER TABLE vm_desired_state ADD COLUMN balloon_enabled INTEGER
    CHECK (balloon_enabled IS NULL OR balloon_enabled IN (0, 1));
ALTER TABLE vm_desired_state ADD COLUMN balloon_size_bytes INTEGER
    CHECK (balloon_size_bytes IS NULL OR balloon_size_bytes >= 0);
ALTER TABLE vm_desired_state ADD COLUMN balloon_deflate_on_oom INTEGER
    CHECK (balloon_deflate_on_oom IS NULL OR balloon_deflate_on_oom IN (0, 1));
ALTER TABLE vm_desired_state ADD COLUMN balloon_free_page_reporting INTEGER
    CHECK (balloon_free_page_reporting IS NULL OR balloon_free_page_reporting IN (0, 1));

-- #1254: live observed actual guest memory from CH `vm.info`
-- `memory_actual_size`, separately from configured memory and host RSS.
-- Nullable: NULL means no live actual value was reported and preserves
-- historical rows/readback semantics (JSON null, never fabricated 0).
ALTER TABLE vm_observed_state ADD COLUMN memory_actual_bytes INTEGER
    CHECK (memory_actual_bytes IS NULL OR memory_actual_bytes >= 0);
ALTER TABLE vm_metrics ADD COLUMN memory_actual_bytes INTEGER
    CHECK (memory_actual_bytes IS NULL OR memory_actual_bytes >= 0);
