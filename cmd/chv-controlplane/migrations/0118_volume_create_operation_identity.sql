-- #974: durable immutable create-transaction ownership marker for the
-- optimistic boot volume inserted in the same transaction as its CreateVm
-- operation.
--
-- Additive only: existing volume_desired_state rows keep NULL and are treated
-- as legacy/absent authority for create-reclaim. The marker is write-once at
-- bootstrap insert; the trigger rejects any update, clear, or backfill.
ALTER TABLE volume_desired_state ADD COLUMN create_operation_id text;

CREATE TRIGGER volume_desired_state_create_operation_immutable
BEFORE UPDATE OF create_operation_id ON volume_desired_state
FOR EACH ROW
WHEN OLD.create_operation_id IS NOT NEW.create_operation_id
BEGIN
    SELECT RAISE(ABORT, 'volume_desired_state.create_operation_id is immutable');
END;
