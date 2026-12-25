-- #1250: stable CHV-owned SMBIOS platform identity.
--
-- Additive only. Every existing VM desired-state row is backfilled exactly
-- once with a server-generated RFC-4122 v4 UUID (canonical lowercase
-- 8-4-4-4-12). The platform serial number is the durable VM id and needs no
-- column. A persisted UUID is never regenerated or overwritten by later
-- upserts; the atomic ensure helper only fills NULL rows.
ALTER TABLE vm_desired_state ADD COLUMN platform_uuid TEXT
    CHECK (platform_uuid IS NULL OR length(platform_uuid) = 36);

-- Correlated per-row subquery forces one fresh randomblob(16) per row.
-- Group 3's first nibble is forced to version 4; group 4's first nibble is
-- forced into the RFC-4122 variant set {8,9,a,b}.
UPDATE vm_desired_state
SET platform_uuid = (
    SELECT lower(
        substr(inner_candidate.h, 1, 8)
        || '-'
        || substr(inner_candidate.h, 9, 4)
        || '-4'
        || substr(inner_candidate.h, 14, 3)
        || '-'
        || substr('89ab', 1 + (random() & 3), 1)
        || substr(inner_candidate.h, 18, 3)
        || '-'
        || substr(inner_candidate.h, 21, 12)
    )
    FROM (
        SELECT candidate.vm_id, lower(hex(randomblob(16))) AS h
        FROM vm_desired_state AS candidate
    ) AS inner_candidate
    WHERE inner_candidate.vm_id = vm_desired_state.vm_id
)
WHERE platform_uuid IS NULL;
