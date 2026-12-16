-- #1054: per-node control-plane -> agent credentials (ADR-029 §6).
--
-- Each enrollment/rotation issues a fresh high-entropy opaque credential bound
-- to one node id and audience (`chv:agent:<node_id>`). The secret is stored
-- encrypted at rest using the control plane's credential-encryption key and
-- is never returned again after the issuing response. Rotation revokes the
-- previous active row for the node rather than deleting it, preserving audit
-- evidence; revocation/tombstone revokes only rows for the affected node.

CREATE TABLE IF NOT EXISTS node_agent_credentials (
    credential_id text PRIMARY KEY,
    node_id text NOT NULL REFERENCES nodes (node_id) ON DELETE CASCADE,
    secret_ciphertext text NOT NULL,
    audience text NOT NULL,
    epoch integer NOT NULL,
    issued_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    issued_by text,
    revoked_at text,
    revoked_reason text,
    revoked_by text,
    UNIQUE (node_id, epoch)
);

-- At most one active (unrevoked) credential per node. Rotation revokes the
-- previous active row before inserting the next epoch, so a duplicate active
-- row is always an invariant violation and must be rejected by the store.
CREATE UNIQUE INDEX IF NOT EXISTS node_agent_credentials_active_node_idx
    ON node_agent_credentials (node_id)
    WHERE revoked_at IS NULL;

CREATE INDEX IF NOT EXISTS node_agent_credentials_node_epoch_idx
    ON node_agent_credentials (node_id, epoch);
