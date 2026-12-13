-- #979: record which CloneVolume operation materialized a target row.
--
-- The clone accept materializes the target before the backend copy runs.
-- A deterministic refusal therefore has to discard a row that never
-- received an artifact, and a same-key replay may only adopt a row this
-- operation itself created. Shape equality is insufficient: another
-- operation can materialize the same source -> target at the same
-- generation after a refusal, and a shape-only replay would then adopt and
-- delete that other operation's row.
--
-- Nullable and additive: only clone targets set it, and rows materialized
-- before this migration keep NULL. A NULL owner is deliberately NOT
-- adoptable by replay or eligible for discard; it is a legacy artifact
-- that requires explicit operator action.

ALTER TABLE volume_desired_state ADD COLUMN clone_operation_id text;
