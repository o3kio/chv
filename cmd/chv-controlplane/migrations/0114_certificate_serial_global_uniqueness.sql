-- cluster-1.0 E01 / ADR-029 §3 / ADR-056 §2: issued certificate serials are
-- globally unique across all nodes and certificate kinds.
--
-- Revocation is keyed by serial alone: a serial is either active or revoked,
-- with no per-node/per-kind namespace. Once migration and node/migration
-- identities can be issued from multiple paths, a duplicate serial would let
-- one issuance mask or orphan the revocation of another. Enforce the invariant
-- in the schema so concurrent or legacy writers cannot reuse a serial.
--
-- Preflight (`db::preflight_0114_certificate_serial_global_uniqueness`) fails
-- closed with an actionable diagnostic if an upgraded database already has
-- duplicate serials; rows are never deleted or rewritten automatically.
CREATE UNIQUE INDEX idx_node_certificate_issued_serials_serial_unique
    ON node_certificate_issued_serials (serial);
