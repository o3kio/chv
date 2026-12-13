-- #959 PR 2: capability negotiation for the agent's legacy-copy replay fence.
--
-- A post-#959 agent advertises `NodeInventory.legacy_copy_replay_v1 = true`
-- when it can replay a cached terminal ack for a re-dispatched legacy
-- snapshot/clone/restore copy. The control plane persists that fact so a
-- later dispatch lane (PR 3) can opt in with the
-- `x-chv-legacy-copy-replay: 1` request-metadata marker.
--
-- Additive and fail-closed: rows written before this migration read 0, and an
-- inventory report from an old agent (field absent) overwrites the column with
-- 0. A node that was downgraded therefore loses the capability instead of
-- inheriting a stale claim. Nothing in this migration enables the marker: the
-- dispatch side stays off until PR 3.

ALTER TABLE node_inventory ADD COLUMN legacy_copy_replay_v1 integer NOT NULL DEFAULT 0;
