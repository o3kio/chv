-- Explicit observed VM power state reported by the node runtime.
-- NULL means "no explicit observation"; it is never derived from the desired
-- projection. Existing rows remain NULL so legacy health-based qualification
-- and #799 unknown-health behavior are unchanged.
ALTER TABLE vm_observed_state ADD COLUMN observed_power_state TEXT;
