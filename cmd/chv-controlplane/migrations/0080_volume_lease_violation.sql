-- E07.4: durable reason for a fail-closed volume lease (D-CL1 rule 3).
--
-- `write_unfenced` is recorded by moving the live row to the existing
-- `suspect` state and storing `<kind>: <reason>` here. `suspect` already means
-- "authority is not trustworthy; refuse everything until operator
-- reconciliation", so no CHECK-constraint rebuild is needed and the row keeps
-- its owner/epoch/expiry for forensics. No backfill: older rows never carried
-- a violation, and `NULL` means "no reported violation".

ALTER TABLE volume_lease ADD COLUMN violation_reason TEXT;
