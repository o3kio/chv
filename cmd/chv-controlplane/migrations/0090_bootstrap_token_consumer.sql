-- E01 §8 follow-up: record which node identity consumed a one-time bootstrap
-- token, so enrollment can distinguish a plain invalid/expired/consumed token
-- (`ENROLLMENT_TOKEN_INVALID`) from a consumed token presented by a different
-- identity (`ENROLLMENT_TOKEN_REUSED`).
--
-- Nullable and additive: tokens consumed before this migration (and reusable
-- tokens, which are never consumed) keep a NULL consumer. A NULL consumer
-- cannot prove a different identity, so reuse of such a row stays INVALID.

ALTER TABLE bootstrap_tokens ADD COLUMN consumed_by_node_id TEXT;
