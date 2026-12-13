-- #972: the durable generation floor is a reserved sequence, not a read.
--
-- Before this migration every mint path (the control plane's `build_meta`
-- process-local counter and the BFF handler mints) read the highest
-- committed generation and then wrote its own. Two concurrent acceptances
-- could observe the same floor, mint below each other, and the newer intent
-- would be refused `STALE_GENERATION` on the agent (#801 fence).
--
-- `generation_sequence` is a single row holding the highest number ever
-- reserved. Allocators advance it with
-- `last = max(max(last, durable floor) + 1, now_ms)` and `RETURNING` inside
-- the same `BEGIN IMMEDIATE` transaction as the operation/desired-state
-- write that consumes the number, so two reservations are always ordered.
--
-- The bootstrap value is the pre-#972 durable floor (#664/#970): an
-- upgraded database never reuses a generation already recorded in desired
-- state or in the operation journal. A number burned by a crash between
-- allocation and commit is acceptable; ordering only requires that
-- generations never repeat or move backwards.

CREATE TABLE generation_sequence (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    last_generation INTEGER NOT NULL
);

INSERT INTO generation_sequence (singleton, last_generation)
SELECT 1, COALESCE(MAX(generation), 0)
FROM (
    SELECT MAX(desired_generation) AS generation FROM vm_desired_state
    UNION ALL
    SELECT MAX(desired_generation) FROM volume_desired_state
    UNION ALL
    SELECT MAX(desired_generation) FROM network_desired_state
    UNION ALL
    SELECT MAX(desired_generation) FROM node_desired_state
    UNION ALL
    SELECT MAX(desired_generation) FROM operations
);
