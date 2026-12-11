-- E07.2b: a volume's image format and migratability (ADR-031 §3).
--
-- `image_type` is the backing image format stord must open: `raw` or
-- `qcow2`. `migratable` records whether the volume is promised to be
-- shareable across hosts; a migratable volume MUST be raw because two
-- hosts cannot share a qcow2 image.
--
-- Backfill rationale: legacy volumes predate the rule and were never
-- promised shareable, so `migratable` backfills to 0 (false). This is
-- deliberate and is NOT the API default: the create API defaults new
-- volumes to migratable = true (ADR-031 §3); only pre-existing rows keep
-- the conservative false.
--
-- Neither column is rewritten by an upsert that does not carry them
-- (`DesiredStateRepository::upsert_volume` binds NULL for an unknown
-- field and preserves the stored value); a format never changes in
-- place.

ALTER TABLE volumes ADD COLUMN image_type TEXT NOT NULL DEFAULT 'raw';
ALTER TABLE volumes ADD COLUMN migratable INTEGER NOT NULL DEFAULT 0;
