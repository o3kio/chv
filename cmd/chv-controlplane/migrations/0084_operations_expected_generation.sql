-- cluster-1.0 E07 / contract §4 rule 10: the destroy caller's expected
-- volume generation. `desired_generation` remains the acceptance-time
-- generation the operation journaled (and the stale/supersession fence); this
-- column keeps the pre-delete generation the caller supplied so dispatch can
-- carry it to the agent for the equality precondition. NULL for every other
-- operation type.
ALTER TABLE operations ADD COLUMN expected_generation integer;
