-- cluster-1.0 E01: durable per-node issued-certificate history (ADR-029 §3).
--
-- `nodes.certificate_serial` / `server_certificate_serial` record only the
-- active identity, and 0077 keeps exactly one predecessor for bounded rotation
-- proof. A node that rotated repeatedly therefore has older issued serials
-- that the row no longer names. The compromise runbook's default revocation
-- must deny every certificate still inside its validity window, including
-- those superseded generations, so every successful issuance is recorded here.
--
-- Retention: rows are kept indefinitely (at least as long as any certificate
-- issued from them can be valid, i.e. the 90-day certificate lifetime). There
-- is deliberately no automatic pruning in this migration or in code; a future
-- pruner must not delete a serial while its certificate can still authenticate.
CREATE TABLE node_certificate_issued_serials (
    node_id TEXT NOT NULL,
    serial TEXT NOT NULL,
    -- 'client' = node-client (agent authenticates to the CP); 'server' =
    -- node-server (agent listener authenticates to the CP dialer).
    kind TEXT NOT NULL CHECK (kind IN ('client', 'server')),
    issued_at TEXT NOT NULL,
    PRIMARY KEY (node_id, serial, kind),
    FOREIGN KEY (node_id) REFERENCES nodes(node_id) ON DELETE CASCADE
);

CREATE INDEX idx_node_certificate_issued_serials_node
    ON node_certificate_issued_serials (node_id, issued_at);

-- Backfill the identities an upgraded install still records: the active
-- client/server pair and the single bounded predecessor pair introduced by
-- 0077. Older serials that an install already pruned from `nodes` are not
-- recoverable; the runbook names that residual explicitly.
INSERT INTO node_certificate_issued_serials (node_id, serial, kind, issued_at)
SELECT node_id, certificate_serial, 'client',
       COALESCE(enrolled_at, updated_at, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
FROM nodes
WHERE certificate_serial IS NOT NULL AND TRIM(certificate_serial) <> ''
ON CONFLICT (node_id, serial, kind) DO NOTHING;

INSERT INTO node_certificate_issued_serials (node_id, serial, kind, issued_at)
SELECT node_id, server_certificate_serial, 'server',
       COALESCE(enrolled_at, updated_at, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
FROM nodes
WHERE server_certificate_serial IS NOT NULL AND TRIM(server_certificate_serial) <> ''
ON CONFLICT (node_id, serial, kind) DO NOTHING;

INSERT INTO node_certificate_issued_serials (node_id, serial, kind, issued_at)
SELECT node_id, previous_certificate_serial, 'client',
       COALESCE(enrolled_at, updated_at, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
FROM nodes
WHERE previous_certificate_serial IS NOT NULL AND TRIM(previous_certificate_serial) <> ''
ON CONFLICT (node_id, serial, kind) DO NOTHING;

INSERT INTO node_certificate_issued_serials (node_id, serial, kind, issued_at)
SELECT node_id, previous_server_certificate_serial, 'server',
       COALESCE(enrolled_at, updated_at, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
FROM nodes
WHERE previous_server_certificate_serial IS NOT NULL
  AND TRIM(previous_server_certificate_serial) <> ''
ON CONFLICT (node_id, serial, kind) DO NOTHING;
