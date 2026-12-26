-- #1253 / ADR-022: additive VM boot contract v1 desired state and image boot capability.
--
-- Legacy rows keep every v1 boot column NULL and continue to dispatch through
-- the historical path-based compatibility path. New direct-kernel rows persist
-- explicit mode plus content-digest boot identity; node-local artifact paths
-- are never stored in the control plane.
ALTER TABLE vm_desired_state ADD COLUMN boot_contract_version INTEGER;
ALTER TABLE vm_desired_state ADD COLUMN boot_v1_mode TEXT;
ALTER TABLE vm_desired_state ADD COLUMN boot_ref_digest TEXT;
ALTER TABLE vm_desired_state ADD COLUMN boot_cmdline TEXT;
ALTER TABLE vm_desired_state ADD COLUMN boot_kernel_release TEXT;

-- Image boot capability metadata (contract §11). Existing imported images
-- retain their historical firmware capability; direct_kernel requires a
-- verified boot artifact set recorded below.
ALTER TABLE images ADD COLUMN boot_firmware_capable INTEGER NOT NULL DEFAULT 1;
ALTER TABLE images ADD COLUMN boot_direct_kernel_capable INTEGER NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS image_boot_sets (
    image_id TEXT NOT NULL REFERENCES images (image_id),
    boot_set_digest TEXT NOT NULL,
    architecture TEXT NOT NULL,
    kernel_release TEXT NOT NULL,
    source_image_digest TEXT NOT NULL,
    kernel_digest TEXT NOT NULL,
    initramfs_digest TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (image_id, boot_set_digest)
);

CREATE INDEX IF NOT EXISTS idx_image_boot_sets_image
    ON image_boot_sets (image_id, created_at DESC);
ALTER TABLE vm_desired_state ADD COLUMN boot_ref_size_bytes INTEGER;
ALTER TABLE vm_desired_state ADD COLUMN boot_ref_media_type TEXT;
ALTER TABLE vm_desired_state ADD COLUMN boot_ref_architecture TEXT;

-- Control-plane registration of the node's configured firmware artifact
-- identity. Bootstrap verifies and materializes the configured firmware into
-- the node-local managed store, then records its content identity here so new
-- v1 firmware VM rows never persist the configured host path.
CREATE TABLE IF NOT EXISTS boot_firmware_artifacts (
    digest TEXT PRIMARY KEY,
    size_bytes INTEGER NOT NULL,
    media_type TEXT NOT NULL,
    architecture TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

CREATE INDEX IF NOT EXISTS idx_boot_firmware_artifacts_arch
    ON boot_firmware_artifacts (architecture, created_at DESC);
