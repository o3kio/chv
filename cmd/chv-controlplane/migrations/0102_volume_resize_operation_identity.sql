-- Row 16: give the in-flight volume resize marker its own owning operation
-- identity.
--
-- `volume_desired_state.resize_to_bytes` is a shared marker: a stale or
-- concurrent resize operation's terminal acknowledgement must not clear a
-- newer resize's pending size, and a successful terminal write must not
-- overwrite a newer accepted resize's `resize_to_bytes`.
--
-- `resize_operation_id` records the `operations.operation_id` that wrote the
-- current resize intent. Core-managed resize accepts bind the marker to their
-- owning operation id and serialise per volume; terminal clearing and success
-- capacity application CAS on that identity. Legacy rows written before this
-- migration (and legacy non-Core resize rows) keep NULL and retain the
-- historical generation-fenced behavior.
--
-- Additive and nullable: attach/snapshot and agent-fragment reconcile do not
-- touch it.

ALTER TABLE volume_desired_state ADD COLUMN resize_operation_id text;
