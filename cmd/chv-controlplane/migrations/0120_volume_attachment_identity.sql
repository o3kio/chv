-- #1203: durable storage attachment identity for volume_desired_state.
--
-- Additive only: existing rows keep NULL. Legacy and stopped/offline
-- attachments deliberately have no stored attachment id and retain the
-- historical `volume_id` identity. Online attachment intent stores the exact
-- explicit safe attachment_id atomically with the attachment pointer and its
-- owning operation; online resize preserves or validates that identity.
-- `attachment_id` follows the canonical safe-id contract used by Core/CP
-- (`chv_common::is_safe_id`): non-empty, at most 128 ASCII characters,
-- `[A-Za-z0-9._-]`, not `.` and containing no `..`.
ALTER TABLE volume_desired_state ADD COLUMN attachment_id TEXT CHECK (
    attachment_id IS NULL
    OR (
        length(attachment_id) > 0
        AND length(attachment_id) <= 128
        AND attachment_id NOT IN ('.', '..')
        AND instr(attachment_id, '..') = 0
        AND instr(attachment_id, char(0)) = 0
        AND attachment_id NOT GLOB '*[^A-Za-z0-9._-]*'
    )
);
