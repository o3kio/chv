-- ADR-053 O2a: durable per-node compatibility feature capability
-- advertisements reported through ServiceVersions.feature_capabilities.
--
-- A row exists only while the node's most recent report advertises at least
-- one token; an absent/empty report deletes the row so stale advertisements
-- are withdrawn and fail closed. Tokens are matched exactly by the control
-- plane at admission/dispatch time; unknown or malformed stored JSON reads as
-- no capabilities.
CREATE TABLE IF NOT EXISTS node_feature_capabilities (
    node_id text PRIMARY KEY REFERENCES nodes (node_id) ON DELETE CASCADE,
    capabilities_json text NOT NULL,
    updated_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
);
