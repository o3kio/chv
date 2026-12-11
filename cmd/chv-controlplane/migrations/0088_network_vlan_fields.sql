-- E03 (ADR-032 / chv-network-model-v1): access-mode VLAN network fields.
--
-- All columns are additive and nullable/defaulted so pre-E03 rows keep
-- their exact current behavior:
--   * vlan_id IS NULL  -> untagged (the historical bridge-only network)
--   * mtu 1500         -> the historical bridge/TAP MTU
--   * dhcp_mode 'chv'  -> the historical per-host dnsmasq behavior
--   * migratable 0     -> host-local, never eligible for live migration
--   * role 'tenant'    -> an ordinary guest network
--
-- `vlan_id` is immutable after creation (ADR-032 §1): a different tag is a
-- different L2 segment and therefore a different network. Runtime validation
-- enforces that; the range CHECK is the last line of defence at the database
-- boundary. 0 (priority tagging) and 4095 (reserved) are deliberately
-- outside the range.

ALTER TABLE networks ADD COLUMN vlan_id INTEGER
    CHECK (vlan_id IS NULL OR (vlan_id BETWEEN 1 AND 4094));
ALTER TABLE networks ADD COLUMN uplink_iface TEXT;
ALTER TABLE networks ADD COLUMN l2_segment_id TEXT;
ALTER TABLE networks ADD COLUMN mtu INTEGER NOT NULL DEFAULT 1500
    CHECK (mtu BETWEEN 1280 AND 9000);
ALTER TABLE networks ADD COLUMN dhcp_mode TEXT NOT NULL DEFAULT 'chv'
    CHECK (dhcp_mode IN ('external', 'chv', 'none'));
ALTER TABLE networks ADD COLUMN migratable INTEGER NOT NULL DEFAULT 0
    CHECK (migratable IN (0, 1));
ALTER TABLE networks ADD COLUMN untagged INTEGER NOT NULL DEFAULT 0
    CHECK (untagged IN (0, 1));
ALTER TABLE networks ADD COLUMN role TEXT NOT NULL DEFAULT 'tenant'
    CHECK (role IN ('management', 'migration', 'storage', 'tenant'));

-- One VLAN per (uplink, tag), cluster-wide (ADR-032 §1, network model §4.1).
-- The partial index only constrains tagged networks: an untagged network has
-- no vlan_id to collide on.
CREATE UNIQUE INDEX IF NOT EXISTS networks_uplink_vlan_unique
    ON networks (uplink_iface, vlan_id)
    WHERE vlan_id IS NOT NULL;

-- At most one untagged (native-VLAN) access network per uplink. Two would
-- silently merge into one L2 (ADR-032 §1); the API refuses it first, and this
-- index is the database-boundary backstop. Legacy internal bridges have no
-- uplink and are excluded.
CREATE UNIQUE INDEX IF NOT EXISTS networks_uplink_untagged_unique
    ON networks (uplink_iface)
    WHERE vlan_id IS NULL AND uplink_iface IS NOT NULL;

-- A tagged network must name the uplink that carries it. SQLite cannot add a
-- table-level CHECK via ALTER TABLE, so the invariant is enforced with
-- triggers (and again at the API/nwd boundary).
CREATE TRIGGER IF NOT EXISTS networks_vlan_requires_uplink_insert
BEFORE INSERT ON networks
WHEN NEW.vlan_id IS NOT NULL
     AND (NEW.uplink_iface IS NULL OR trim(NEW.uplink_iface) = '')
BEGIN
    SELECT RAISE(ABORT, 'vlan_id requires uplink_iface');
END;

CREATE TRIGGER IF NOT EXISTS networks_vlan_requires_uplink_update
BEFORE UPDATE OF vlan_id, uplink_iface ON networks
WHEN NEW.vlan_id IS NOT NULL
     AND (NEW.uplink_iface IS NULL OR trim(NEW.uplink_iface) = '')
BEGIN
    SELECT RAISE(ABORT, 'vlan_id requires uplink_iface');
END;

-- A migratable network must prove its shared L2 (network model §4.3). Without
-- an operator-declared l2_segment_id, two hosts cannot be shown to share the
-- broadcast domain.
CREATE TRIGGER IF NOT EXISTS networks_migratable_requires_l2_insert
BEFORE INSERT ON networks
WHEN NEW.migratable != 0
     AND (NEW.l2_segment_id IS NULL OR trim(NEW.l2_segment_id) = '')
BEGIN
    SELECT RAISE(ABORT, 'migratable network requires l2_segment_id');
END;

CREATE TRIGGER IF NOT EXISTS networks_migratable_requires_l2_update
BEFORE UPDATE OF migratable, l2_segment_id ON networks
WHEN NEW.migratable != 0
     AND (NEW.l2_segment_id IS NULL OR trim(NEW.l2_segment_id) = '')
BEGIN
    SELECT RAISE(ABORT, 'migratable network requires l2_segment_id');
END;

-- A migratable network must never be handed to CHV's per-host dnsmasq: two
-- hosts on one L2 would run two DHCP servers (ADR-032 §5). The API refuses
-- this first; the database refuses it too so a legacy/fragment writer cannot
-- create the state that the datapath is required to reject.
CREATE TRIGGER IF NOT EXISTS networks_migratable_forbids_chv_dhcp_insert
BEFORE INSERT ON networks
WHEN NEW.migratable != 0 AND NEW.dhcp_mode = 'chv'
BEGIN
    SELECT RAISE(ABORT, 'migratable network cannot use chv DHCP');
END;

CREATE TRIGGER IF NOT EXISTS networks_migratable_forbids_chv_dhcp_update
BEFORE UPDATE OF migratable, dhcp_mode ON networks
WHEN NEW.migratable != 0 AND NEW.dhcp_mode = 'chv'
BEGIN
    SELECT RAISE(ABORT, 'migratable network cannot use chv DHCP');
END;

-- A declared l2_segment_id asserts a cluster-scoped broadcast domain, so CHV's
-- per-host dnsmasq is unsafe even when the network is currently
-- `migratable = 0` (cluster spec §5.9). Single-host/lab VLANs leave the
-- segment unset and keep CHV DHCP.
CREATE TRIGGER IF NOT EXISTS networks_segment_forbids_chv_dhcp_insert
BEFORE INSERT ON networks
WHEN NEW.dhcp_mode = 'chv'
     AND NEW.l2_segment_id IS NOT NULL
     AND trim(NEW.l2_segment_id) != ''
BEGIN
    SELECT RAISE(ABORT, 'a network declaring l2_segment_id cannot use chv DHCP');
END;

CREATE TRIGGER IF NOT EXISTS networks_segment_forbids_chv_dhcp_update
BEFORE UPDATE OF l2_segment_id, dhcp_mode ON networks
WHEN NEW.dhcp_mode = 'chv'
     AND NEW.l2_segment_id IS NOT NULL
     AND trim(NEW.l2_segment_id) != ''
BEGIN
    SELECT RAISE(ABORT, 'a network declaring l2_segment_id cannot use chv DHCP');
END;
