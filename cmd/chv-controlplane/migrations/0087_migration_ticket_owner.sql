-- cluster-1.0 E09 review: handoff-ticket ownership and single-active-migration
-- admission.
--
-- 1. `handoff_operation_id` records which migration owns a prepared
--    `E+1` ticket. Before this column, abandoned-ticket cleanup could only
--    match the destination node, so a reaper for attempt N could release the
--    live ticket of attempt N+1 to the same destination (observed in the lab
--    as `NFS_LEASE_INVALID` after a rollback). New tickets record their
--    operation; admission/cleanup can now target exactly one migration.
--    Rows prepared before this migration keep NULL and fall back to the
--    previous destination-scoped cleanup, which is safe because no
--    post-upgrade attempt can be confused with them.
--
-- 2. The contract (`chv-live-migration-v1` §4 rule 3) requires at most one
--    non-terminal migration per VM, enforced in the store. The handler check
--    is a check-then-act race; this partial unique index makes the journal
--    write itself the admission decision. A control-plane database that
--    already violates the invariant fails this migration loudly rather than
--    silently discarding a live row; such a database needs operator review.
ALTER TABLE volume_lease ADD COLUMN handoff_operation_id TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS ux_migrations_one_active_per_vm
    ON migrations (vm_id)
    WHERE phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention');
