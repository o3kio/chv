-- Online node enrollment (#1350): one-time WebUI invitations and shared CLI
-- join tokens.
--
-- Additive only. Existing bootstrap_tokens rows keep NULL intended_node_id /
-- revoked_at / invitation_id, preserving the legacy manual bootstrap flow.
-- Neither invitations nor join-token rows store plaintext secrets: both keep
-- only SHA-256 hashes and public bootstrap metadata. Creating or consuming an
-- invitation never writes existing node/service/config state beyond the
-- normal enrollment commit performed by EnrollNode.

ALTER TABLE bootstrap_tokens ADD COLUMN intended_node_id TEXT;
ALTER TABLE bootstrap_tokens ADD COLUMN revoked_at TEXT;
ALTER TABLE bootstrap_tokens ADD COLUMN invitation_id TEXT;

CREATE TABLE IF NOT EXISTS node_enrollment_invitations (
    invitation_id TEXT PRIMARY KEY,
    node_id TEXT NOT NULL,
    display_name TEXT,
    expected_advertise_addr TEXT NOT NULL,
    intent_kind TEXT NOT NULL DEFAULT 'new'
        CHECK (intent_kind IN ('new', 'reenroll')),
    token_hash TEXT NOT NULL UNIQUE,
    bootstrap_certificate_serial TEXT NOT NULL UNIQUE,
    bootstrap_not_after TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'consumed', 'cancelled', 'expired')),
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    created_by TEXT NOT NULL,
    consumed_at TEXT,
    consumed_by_node_id TEXT,
    cancelled_at TEXT,
    cancelled_by TEXT,
    cancel_reason TEXT
);

-- At most one pending invitation per node id. Expired rows are transitioned
-- to `expired` by the create transaction before this index is checked, so a
-- stale row can never block reissue.
CREATE UNIQUE INDEX IF NOT EXISTS idx_node_enrollment_invitations_pending_node
    ON node_enrollment_invitations (node_id)
    WHERE status = 'pending';
CREATE INDEX IF NOT EXISTS idx_node_enrollment_invitations_status_expiry
    ON node_enrollment_invitations (status, expires_at);
CREATE INDEX IF NOT EXISTS idx_node_enrollment_invitations_created_at
    ON node_enrollment_invitations (created_at);

CREATE TABLE IF NOT EXISTS node_join_tokens (
    token_id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    label TEXT NOT NULL,
    intended_node_id TEXT,
    max_uses INTEGER NOT NULL CHECK (max_uses >= 1 AND max_uses <= 1000),
    use_count INTEGER NOT NULL DEFAULT 0 CHECK (use_count >= 0),
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    created_by TEXT NOT NULL,
    last_used_at TEXT,
    revoked_at TEXT,
    revoked_by TEXT,
    revoke_reason TEXT,
    CHECK (use_count <= max_uses)
);

CREATE INDEX IF NOT EXISTS idx_node_join_tokens_expiry
    ON node_join_tokens (expires_at);
CREATE INDEX IF NOT EXISTS idx_node_join_tokens_revoked
    ON node_join_tokens (revoked_at);
