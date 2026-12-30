use crate::audit_outbox::{enqueue_adopted_row, AuditOutboxInsert};
use crate::migration_tls_metadata::{
    record_issued_migration_tls_on, validate_issued_migration_tls_metadata,
    IssuedMigrationTlsMetadata,
};
use crate::nfs_mounts::{NfsMountRepository, NFS_MOUNT_STALE_AFTER_MS};
use crate::node_agent_credentials::{
    issue_or_rotate_node_agent_credential_on, revoke_node_agent_credentials_on,
    IssuedNodeAgentCredential, PreparedNodeAgentCredential,
};
use crate::{StoreError, StorePool};
use chv_controlplane_types::domain::{Generation, NodeId, NodeState};
use chv_controlplane_types::transport::NodeTransport;
use std::collections::HashSet;

/// `node_inventory.authority_mode` values (#378) — the agent config's
/// kebab-case authority-mode spellings, persisted verbatim by inventory
/// ingestion and compared by accept-time policy checks.
pub const AUTHORITY_MODE_LEGACY: &str = "legacy";
pub const AUTHORITY_MODE_CORE_MANAGED: &str = "core-managed";

/// Row 1: `operations.correlation_id` marker recording the authority class
/// under which a CreateVolume operation was accepted (`legacy` or
/// `core-managed`). The orchestrator refuses to dispatch or replay an
/// operation after the node's authority mode changes. Rows predating this
/// marker have no prefix and retain their historical dispatch semantics.
pub const VOLUME_CREATE_AUTHORITY_PREFIX: &str = "volume-create-authority=";
/// Row 16: durable marker recording the authority class under which a
/// Core-managed `ResizeVolume` was accepted. Encoded as the segment
/// `;volume-resize-authority=<legacy|core-managed>` after the dispatch
/// payload in `operations.correlation_id`, so the legacy `size=<bytes>`
/// payload parser remains byte-compatible.
pub const VOLUME_RESIZE_AUTHORITY_PREFIX: &str = "volume-resize-authority=";
/// Row 10: durable authority marker for the snapshot/clone copy family.
/// Encoded as a prefix on `operations.idempotency_key`
/// (`volume-copy-authority=<authority>;<base key>`) so the historical
/// `correlation_id` payload (`snapshot_name` / `source=...`) and the exact
/// clone discard/reclaim guards remain byte-compatible. Only Core-managed
/// SnapshotVolume/CloneVolume rows are marked; unmarked historical rows keep
/// their implicit legacy semantics.
pub const VOLUME_COPY_AUTHORITY_PREFIX: &str = "volume-copy-authority=";
/// #1249: durable authority marker for Core-managed `InjectNmiVm` rows.
/// Encoded as a prefix on `operations.idempotency_key`
/// (`inject-nmi-authority=<authority>;<base key>`) so legacy rows keep their
/// historical `request:<id>` key shape and never enter Core-journal
/// observation/re-dispatch. Only Core-managed rows are marked.
pub const INJECT_NMI_AUTHORITY_PREFIX: &str = "inject-nmi-authority=";
pub const AUTHORITY_MODE_CORE_NATIVE: &str = "core-native";

/// ADR-053 O2a compatibility feature capability token for online volume
/// resize. Absence from a node's durable capability report is a refusal for
/// online resize requests; it never permits a legacy fallback.
pub const ONLINE_VOLUME_RESIZE_CAPABILITY: &str = "online-volume-resize";

/// ADR-053 O2b compatibility feature capability token for online disk attach.
/// Default off and unadvertised: absence from a node's durable capability
/// report is a refusal for online attach requests; it never permits a stopped
/// or legacy fallback.
pub const ONLINE_VOLUME_ATTACH_CAPABILITY: &str = "online-volume-attach";

/// ADR-053 O2c compatibility feature capability token for online NIC attach.
/// Default off and unadvertised: absence from a node's durable capability
/// report is a refusal for online NIC attach requests; it never permits a
/// stopped or legacy fallback.
pub const ONLINE_NIC_ATTACH_CAPABILITY: &str = "online-nic-attach";

/// #1213 compatibility feature capability token for stopped-VM ISO media
/// attach/detach. Default off and unadvertised: absence from a node's durable
/// capability report refuses the operation before journaling.
pub const ISO_MEDIA_ATTACH_CAPABILITY: &str = "iso-media-attach";

/// #1213 compatibility feature capability token for firmware boot-order
/// editing. Default off and unadvertised until lab qualification proves
/// firmware honors payload ordering.
pub const BOOT_ORDER_ORDERING_CAPABILITY: &str = "boot-order-ordering";

/// Parse the copy authority marker from an operation idempotency key.
/// Returns `None` when the key is unmarked or the marker is malformed.
pub fn volume_copy_authority_from_key(key: &str) -> Option<&str> {
    let rest = key.strip_prefix(VOLUME_COPY_AUTHORITY_PREFIX)?;
    let (authority, suffix) = rest.split_once(';')?;
    if authority.is_empty() || suffix.is_empty() || authority.contains(';') {
        return None;
    }
    Some(authority)
}

/// Decorate a generated SnapshotVolume/CloneVolume idempotency key with the
/// durable authority marker. Explicit legacy rows keep their historical raw
/// key shape.
pub fn volume_copy_key_with_authority(key: String, authority: &str) -> String {
    if authority == AUTHORITY_MODE_CORE_MANAGED {
        format!("{VOLUME_COPY_AUTHORITY_PREFIX}{authority};{key}")
    } else {
        key
    }
}

/// Parse the NMI authority marker from an operation idempotency key.
/// Returns `None` when the key is unmarked or the marker is malformed.
pub fn inject_nmi_authority_from_key(key: &str) -> Option<&str> {
    let rest = key.strip_prefix(INJECT_NMI_AUTHORITY_PREFIX)?;
    let (authority, suffix) = rest.split_once(';')?;
    if authority.is_empty() || suffix.is_empty() || authority.contains(';') {
        return None;
    }
    Some(authority)
}

/// Decorate a generated `InjectNmiVm` idempotency key with the durable
/// authority marker. Explicit legacy rows keep their historical raw key
/// shape.
pub fn inject_nmi_key_with_authority(key: String, authority: &str) -> String {
    if authority == AUTHORITY_MODE_CORE_MANAGED {
        format!("{INJECT_NMI_AUTHORITY_PREFIX}{authority};{key}")
    } else {
        key
    }
}

/// How long after a rotation a superseded (previous) client serial may prove
/// possession of the node identity.
///
/// The only legitimate use is a rotation whose response was lost after the
/// control plane committed: the agent still serves the certificate it held
/// before that rotation and retries immediately. The window must therefore be
/// long enough for the agent's retry loop and short enough that a stolen
/// superseded certificate quickly stops being usable authority.
///
/// Agents rotate every 12 h, so 24 h (two intervals) also gives the displaced
/// live credential a full opportunity to reclaim rotation even if an attacker
/// consumes the predecessor first. After the window the recorded predecessor
/// is dead and only the current serial can rotate.
pub const PREVIOUS_CERTIFICATE_PROOF_WINDOW_SECS: i64 = 24 * 60 * 60;

const UPSERT_NODE_SQL: &str = r#"
INSERT INTO nodes (
    node_id,
    hostname,
    display_name,
    certificate_serial,
    agent_version,
    control_plane_version,
    enrolled_at,
    last_seen_at,
    updated_at,
    agent_transport,
    agent_grpc_address,
    agent_grpc_port,
    agent_advertise_addr,
    server_certificate_serial
)
VALUES (
    $1,
    $2,
    $3,
    $4,
    $5,
    $6,
    strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch'),
    COALESCE($9, 'unix'),
    $10,
    $11,
    $12,
    $14
)
ON CONFLICT (node_id) DO UPDATE SET
    hostname = EXCLUDED.hostname,
    display_name = EXCLUDED.display_name,
    certificate_serial = EXCLUDED.certificate_serial,
    -- A (re-)enrollment is a new identity lineage: an identity issued before
    -- it must never satisfy rotation proof-of-possession.
    previous_certificate_serial = NULL,
    previous_server_certificate_serial = NULL,
    previous_certificate_proof_expires_at = NULL,
    -- The node-server serial is learned later than the node-client serial.
    -- An upsert that does not carry it (inventory/re-enrollment paths) must
    -- never wipe an already-issued server identity (ADR-029 §3).
    server_certificate_serial = COALESCE(
        EXCLUDED.server_certificate_serial,
        nodes.server_certificate_serial
    ),
    agent_version = EXCLUDED.agent_version,
    control_plane_version = EXCLUDED.control_plane_version,
    enrolled_at = COALESCE(EXCLUDED.enrolled_at, nodes.enrolled_at),
    last_seen_at = EXCLUDED.last_seen_at,
    updated_at = EXCLUDED.updated_at,
    -- Re-enrollment is the enrollment/upsert path: write a fresh advertisement
    -- when one is present, and always advance the endpoint generation by
    -- exactly one so pooled clients are fenced (ADR-029 §4).
    agent_transport = CASE WHEN $13 THEN $9 ELSE nodes.agent_transport END,
    agent_grpc_address = CASE WHEN $13 THEN $10 ELSE nodes.agent_grpc_address END,
    agent_grpc_port = CASE WHEN $13 THEN $11 ELSE nodes.agent_grpc_port END,
    agent_advertise_addr = CASE WHEN $13 THEN $12 ELSE nodes.agent_advertise_addr END,
    agent_endpoint_generation = nodes.agent_endpoint_generation + 1
WHERE nodes.removed_at IS NULL
"#;

/// Atomically persist a learned endpoint from inventory and advance the
/// generation only when the advertised endpoint changed. `IS NOT` is SQLite's
/// NULL-safe distinctness check, so a first advertisement still compares
/// correctly. A changed `agent_advertise_addr` is an address change and must
/// fence pooled clients (ADR-029 §4).
const UPDATE_NODE_ENDPOINT_SQL: &str = r#"
UPDATE nodes SET
    agent_transport = $2,
    agent_grpc_address = $3,
    agent_grpc_port = $4,
    agent_advertise_addr = $5,
    agent_endpoint_generation = agent_endpoint_generation + CASE
        WHEN agent_transport IS NOT $2
          OR agent_grpc_address IS NOT $3
          OR agent_grpc_port IS NOT $4
          OR agent_advertise_addr IS NOT $5
        THEN 1
        ELSE 0
    END,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch')
WHERE node_id = $1 AND removed_at IS NULL
"#;

const ENSURE_NODE_RECORD_SQL: &str = r#"
INSERT INTO nodes (
    node_id,
    hostname,
    display_name,
    enrolled_at,
    last_seen_at,
    updated_at
)
VALUES (
    $1,
    $2,
    $3,
    strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch')
)
ON CONFLICT (node_id) DO UPDATE SET
    hostname = CASE
        WHEN nodes.hostname = nodes.node_id OR nodes.hostname = '' THEN EXCLUDED.hostname
        ELSE nodes.hostname
    END,
    display_name = CASE
        WHEN nodes.display_name = nodes.node_id OR nodes.display_name = '' THEN EXCLUDED.display_name
        ELSE nodes.display_name
    END,
    -- A periodic report promotes the base membership from enrollment to
    -- active, but never overwrites an operator-set cordoned/maintenance
    -- state or a removed tombstone (the WHERE below blocks removed rows).
    membership_state = CASE
        WHEN nodes.membership_state IN ('enrolled', 'active') THEN 'active'
        ELSE nodes.membership_state
    END,
    last_seen_at = EXCLUDED.last_seen_at,
    updated_at = EXCLUDED.updated_at
WHERE nodes.removed_at IS NULL
"#;

const UPSERT_NODE_INVENTORY_SQL: &str = r#"
INSERT INTO node_inventory (
    node_id,
    architecture,
    kernel_version,
    os_release,
    cpu_count,
    memory_bytes,
    disk_bytes,
    cloud_hypervisor_version,
    chv_agent_version,
    chv_stord_version,
    chv_nwd_version,
    host_bundle_version,
    inventory_status,
    storage_classes,
    network_capabilities,
    labels,
    hypervisor_capabilities,
    authority_mode,
    legacy_copy_replay_v1,
    last_reported_at,
    updated_at
)
VALUES (
    $1,
    $2,
    $3,
    $4,
    $5,
    $6,
    $7,
    $8,
    $9,
    $10,
    $11,
    $12,
    $13,
    $14,
    $15,
    $16,
    $17,
    $18,
    $19,
    strftime('%Y-%m-%dT%H:%M:%SZ', $20 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $20 / 1000.0, 'unixepoch')
)
ON CONFLICT (node_id) DO UPDATE SET
    architecture = EXCLUDED.architecture,
    kernel_version = EXCLUDED.kernel_version,
    os_release = EXCLUDED.os_release,
    cpu_count = EXCLUDED.cpu_count,
    memory_bytes = EXCLUDED.memory_bytes,
    disk_bytes = EXCLUDED.disk_bytes,
    cloud_hypervisor_version = COALESCE(EXCLUDED.cloud_hypervisor_version, node_inventory.cloud_hypervisor_version),
    chv_agent_version = COALESCE(EXCLUDED.chv_agent_version, node_inventory.chv_agent_version),
    chv_stord_version = COALESCE(EXCLUDED.chv_stord_version, node_inventory.chv_stord_version),
    chv_nwd_version = COALESCE(EXCLUDED.chv_nwd_version, node_inventory.chv_nwd_version),
    host_bundle_version = COALESCE(EXCLUDED.host_bundle_version, node_inventory.host_bundle_version),
    inventory_status = EXCLUDED.inventory_status,
    storage_classes = EXCLUDED.storage_classes,
    network_capabilities = EXCLUDED.network_capabilities,
    labels = EXCLUDED.labels,
    hypervisor_capabilities = EXCLUDED.hypervisor_capabilities,
    -- COALESCE, like the version columns: an agent that reports no mode
    -- (pre-#378 binaries, UNSPECIFIED) must not wipe a mode a previous
    -- report established. A mode flip always reports a non-NULL value and
    -- overwrites.
    authority_mode = COALESCE(EXCLUDED.authority_mode, node_inventory.authority_mode),
    -- #959: unlike authority_mode this is NOT COALESCEd. An absent field
    -- (pre-#959 agent) decodes to false and must withdraw a previously
    -- advertised capability, so a downgraded node is never trusted to replay.
    legacy_copy_replay_v1 = EXCLUDED.legacy_copy_replay_v1,
    last_reported_at = EXCLUDED.last_reported_at,
    updated_at = EXCLUDED.updated_at
"#;

const INSERT_NODE_VERSION_SQL: &str = r#"
INSERT INTO node_versions (
    node_id,
    component_name,
    version,
    source,
    reported_at
)
VALUES (
    $1,
    $2,
    $3,
    $4,
    strftime('%Y-%m-%dT%H:%M:%SZ', $5 / 1000.0, 'unixepoch')
)
"#;

const UPDATE_NODE_AGENT_VERSION_SQL: &str = r#"
UPDATE nodes SET
    agent_version = $2,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch')
WHERE node_id = $1
  AND (agent_version IS NULL OR agent_version <> $2)
"#;

const UPDATE_NODE_CERTIFICATE_SQL: &str = r#"
UPDATE nodes SET
    certificate_serial = $2,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
WHERE node_id = $1
"#;

/// Record every serial the control plane has ever issued to a node.
///
/// The active identity columns and the single rotation predecessor are not
/// enough for containment: a node that rotated several times still holds
/// older, unexpired certificates whose serials no longer appear in `nodes`.
/// This table is the durable issuance history the default compromise
/// revocation reads. Rows are append-only (retained indefinitely, and always
/// longer than the 90-day certificate lifetime).
const INSERT_ISSUED_CERTIFICATE_SERIAL_SQL: &str = r#"
INSERT INTO node_certificate_issued_serials (
    node_id,
    serial,
    kind,
    issued_at
)
VALUES (
    $1,
    $2,
    $3,
    COALESCE($4, strftime('%Y-%m-%dT%H:%M:%SZ','now'))
)
"#;

const SELECT_ISSUED_CERTIFICATE_SERIALS_SQL: &str = r#"
SELECT node_id, serial, kind, issued_at
FROM node_certificate_issued_serials
WHERE node_id = ?
ORDER BY issued_at, rowid
"#;

/// Compare-and-swap certificate rotation, atomically updating both node
/// identities (ADR-029 §3).
///
/// Only update when the caller still holds the node-client serial that is
/// currently recorded for the node. This is the store-level half of
/// certificate-rotation proof-of-possession (#661): the service checks the
/// presented peer certificate serial before minting a new cert, and this
/// conditional write closes the remaining race between that check and the
/// commit.
///
/// `$4` is the new node-server serial. It is nullable at this slice: the
/// certificate issuer cannot mint a node-server identity yet (E01.3a-2), so the
/// caller passes `None` and `COALESCE` preserves any existing server serial
/// rather than wiping it. When `Some`, both columns change in the same
/// statement.
///
/// The same successful compare-and-swap advances
/// `agent_endpoint_generation` by exactly one. That column is the control
/// plane's client-pool key (ADR-029 §4, contract invariant I7): without the
/// bump the pool would keep dispatching over a channel established with the
/// pre-rotation node-server certificate. A stale expected serial, a revoked
/// serial, or a tombstoned node fails the `WHERE`, so no generation is
/// consumed.
///
/// A serial present in `node_certificate_revocations` never matches, even
/// when it is still the recorded active serial: revoking a stolen certificate
/// must also kill rotation, otherwise the thief could present the stolen
/// certificate and walk away with a freshly minted, not-yet-revoked one.
/// Callers see `Ok(false)` and must not hand out key material.
const ROTATE_NODE_CERTIFICATE_SQL: &str = r#"
UPDATE nodes SET
    certificate_serial = $3,
    -- The displaced current credential becomes the single predecessor in both
    -- cases. A current-proof rotation records the serial it just superseded;
    -- a predecessor-proof rotation consumes that predecessor and promotes the
    -- live credential it displaced, so a superseded serial is single-use and
    -- the legitimate current holder is never locked out of rotation.
    previous_certificate_serial = certificate_serial,
    previous_certificate_proof_expires_at = strftime('%Y-%m-%dT%H:%M:%SZ','now', $6),
    server_certificate_serial = COALESCE($4, server_certificate_serial),
    previous_server_certificate_serial = CASE
        WHEN $4 IS NOT NULL THEN server_certificate_serial
        ELSE previous_server_certificate_serial
    END,
    agent_endpoint_generation = agent_endpoint_generation + 1,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
WHERE node_id = $1 AND certificate_serial = $2
  AND removed_at IS NULL
  -- The proof must be the current serial, or the single recorded predecessor
  -- while its recovery window is open. An arbitrary, older, consumed, or
  -- expired serial is refused here even if the caller's pre-check were
  -- bypassed.
  AND (
      $5 = certificate_serial
      OR (
          $5 = previous_certificate_serial
          AND previous_certificate_proof_expires_at IS NOT NULL
          AND previous_certificate_proof_expires_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now')
      )
  )
  AND NOT EXISTS (
      SELECT 1 FROM node_certificate_revocations
      WHERE certificate_serial IN ($2, $5)
  )
"#;

const UPSERT_BOOTSTRAP_RESULT_SQL: &str = r#"
INSERT INTO node_bootstrap_results (
    node_id,
    operation_id,
    success,
    error_message,
    details,
    started_at,
    completed_at
)
VALUES (
    $1,
    $2,
    $3,
    $4,
    $5,
    strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch')
)
ON CONFLICT (node_id) DO UPDATE SET
    operation_id = EXCLUDED.operation_id,
    success = EXCLUDED.success,
    error_message = EXCLUDED.error_message,
    details = EXCLUDED.details,
    started_at = EXCLUDED.started_at,
    completed_at = EXCLUDED.completed_at,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
"#;

const PATCH_NODE_STATE_PRESERVING_POLICY_SQL: &str = r#"
INSERT INTO node_desired_state (
    node_id,
    desired_generation,
    desired_state,
    requested_by,
    updated_by,
    state_reason,
    scheduling_paused,
    allow_workload_stop,
    requested_at,
    updated_at
)
SELECT
    $1,
    $2,
    $3,
    $4,
    $5,
    $6,
    false,
    NULL,
    strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch')
WHERE EXISTS (
    SELECT 1 FROM nodes
    WHERE node_id = $1 AND removed_at IS NULL
)
ON CONFLICT (node_id) DO UPDATE SET
    desired_generation = EXCLUDED.desired_generation,
    desired_state = EXCLUDED.desired_state,
    requested_by = EXCLUDED.requested_by,
    updated_by = EXCLUDED.updated_by,
    state_reason = EXCLUDED.state_reason,
    requested_at = EXCLUDED.requested_at,
    updated_at = EXCLUDED.updated_at
WHERE node_desired_state.desired_generation <= EXCLUDED.desired_generation
  AND EXISTS (
      SELECT 1 FROM nodes
      WHERE node_id = $1 AND removed_at IS NULL
  )
"#;

const PATCH_NODE_SCHEDULING_SQL: &str = r#"
UPDATE node_desired_state SET
    desired_generation = $2,
    requested_by = $3,
    updated_by = $4,
    scheduling_paused = $5,
    requested_at = strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch'),
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch')
WHERE node_id = $1
  AND desired_generation <= $2
  AND EXISTS (
      SELECT 1 FROM nodes
      WHERE node_id = $1 AND removed_at IS NULL
  )
"#;

const PATCH_NODE_DRAIN_INTENT_SQL: &str = r#"
INSERT INTO node_desired_state (
    node_id,
    desired_generation,
    desired_state,
    requested_by,
    updated_by,
    state_reason,
    scheduling_paused,
    allow_workload_stop,
    requested_at,
    updated_at
)
SELECT
    $1,
    $2,
    'Draining',
    $3,
    $4,
    NULL,
    false,
    $5,
    strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch')
WHERE EXISTS (
    SELECT 1 FROM nodes
    WHERE node_id = $1 AND removed_at IS NULL
)
ON CONFLICT (node_id) DO UPDATE SET
    desired_generation = EXCLUDED.desired_generation,
    desired_state = EXCLUDED.desired_state,
    requested_by = EXCLUDED.requested_by,
    updated_by = EXCLUDED.updated_by,
    allow_workload_stop = EXCLUDED.allow_workload_stop,
    requested_at = EXCLUDED.requested_at,
    updated_at = EXCLUDED.updated_at
WHERE node_desired_state.desired_generation <= EXCLUDED.desired_generation
  AND EXISTS (
      SELECT 1 FROM nodes
      WHERE node_id = $1 AND removed_at IS NULL
  )
"#;

const NODE_LIFECYCLE_SQL: &str = r#"
SELECT
    n.node_id,
    n.removed_at,
    n.membership_state,
    COALESCE(NULLIF(nds.desired_state, ''), 'TenantReady') AS desired_state,
    COALESCE(NULLIF(nos.observed_state, ''), 'Unknown') AS observed_state,
    nos.health_status,
    -- D-CL3 uses strict `>` boundaries (15/30/45 s), so a fractional age
    -- above the bound must never round back down onto it. CEIL keeps the
    -- boundary exact: 15.0 is fresh, 15.0001 is not.
    CASE
        WHEN nos.last_seen_at IS NULL OR nos.last_seen_at = '' THEN NULL
        ELSE MAX(
            0,
            (CAST((julianday('now') - julianday(nos.last_seen_at)) * 86400000 AS INTEGER) + 999) / 1000
        )
    END AS heartbeat_age_seconds,
    CASE WHEN nos.node_id IS NULL THEN 0 ELSE 1 END AS has_observation,
    CASE
        WHEN ni.last_reported_at IS NULL OR ni.last_reported_at = '' THEN NULL
        ELSE MAX(
            0,
            (CAST((julianday('now') - julianday(ni.last_reported_at)) * 86400000 AS INTEGER) + 999) / 1000
        )
    END AS inventory_age_seconds,
    CASE WHEN ni.node_id IS NULL THEN 0 ELSE 1 END AS has_inventory,
    COALESCE(nds.scheduling_paused, 0) AS scheduling_paused
FROM nodes n
LEFT JOIN node_desired_state nds ON nds.node_id = n.node_id
LEFT JOIN node_observed_state nos ON nos.node_id = n.node_id
LEFT JOIN node_inventory ni ON ni.node_id = n.node_id
WHERE n.node_id = ?
"#;

const NODE_WORKLOADS_SQL: &str = r#"
SELECT
    v.vm_id,
    COALESCE(vds.target_node_id, vos.node_id, v.node_id) AS node_id,
    vds.desired_power_state,
    vos.runtime_status,
    CASE WHEN vos.vm_id IS NULL THEN 0 ELSE 1 END AS has_observation
FROM live_vms v
LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
LEFT JOIN vm_observed_state vos ON vos.vm_id = v.vm_id
WHERE vds.target_node_id = ?
   OR vos.node_id = ?
   -- Fail closed: the last recorded placement in `vms.node_id` keeps a VM
   -- in the removal workload set even when a newer desired target points
   -- elsewhere and no observation exists yet. This file is intentionally
   -- conservative: a stale record delays removal, it never hides a VM that
   -- might still run on the host.
   OR v.node_id = ?
ORDER BY v.vm_id
"#;

const SELECT_NODE_TOMBSTONE_SQL: &str = r#"
SELECT removed_at, certificate_serial
FROM nodes
WHERE node_id = ?
"#;

const SELECT_NODE_TRANSPORT_SQL: &str = r#"
SELECT
    node_id,
    agent_transport,
    agent_grpc_address,
    agent_grpc_port,
    agent_advertise_addr,
    agent_endpoint_generation
FROM nodes
WHERE node_id = ? AND removed_at IS NULL
"#;

/// The live row's denylist state, computed in one statement.
///
/// Both recorded identities are checked against `node_certificate_revocations`
/// in SQL so a dispatch/placement caller never needs a per-serial round trip
/// (and cannot accidentally check only one of the two node identities).
const SELECT_NODE_IDENTITY_REVOCATION_SQL: &str = r#"
SELECT
    n.node_id,
    n.certificate_serial,
    n.server_certificate_serial,
    CASE WHEN EXISTS (
        SELECT 1
        FROM node_certificate_revocations r
        WHERE (
            n.certificate_serial IS NOT NULL
            AND TRIM(n.certificate_serial) <> ''
            AND r.certificate_serial = n.certificate_serial
        ) OR (
            n.server_certificate_serial IS NOT NULL
            AND TRIM(n.server_certificate_serial) <> ''
            AND r.certificate_serial = n.server_certificate_serial
        )
    ) THEN 1 ELSE 0 END AS identity_revoked
FROM nodes n
WHERE n.node_id = ? AND n.removed_at IS NULL
"#;

const TOMBSTONE_NODE_SQL: &str = r#"
UPDATE nodes SET
    removed_at = strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch'),
    removed_by = $2,
    removed_reason = $3,
    agent_ws_address = NULL,
    membership_state = 'removed',
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch')
WHERE node_id = $1 AND removed_at IS NULL
"#;

const PAUSE_NODE_SCHEDULING_ON_REMOVAL_SQL: &str = r#"
UPDATE node_desired_state SET
    scheduling_paused = 1,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $2 / 1000.0, 'unixepoch')
WHERE node_id = $1
"#;

const FAIL_NODE_OPERATIONS_ON_REMOVAL_SQL: &str = concat!(
    r#"
UPDATE operations SET
    status = 'Failed',
    error_code = 'NODE_REMOVED',
    error_message = $3,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch'),
    completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch')
WHERE operation_id != $1
  -- Every remaining non-terminal operation can be failed here: queued work
  -- has not reached the agent, and a non-stop `Running` operation has
  -- already caused the caller to refuse this transaction (see the in-flight
  -- check). A `Running` stop intent is part of the removal itself and is
  -- safe to terminalize because removal confirmed the VM stopped.
  --
  -- Legacy retryable `Failed` rows for the five synchronous node controls
  -- are also terminalized here: they remain retryable in the node-control
  -- reuse/failure guards, so removal must win over their old failure code
  -- instead of leaving them eligible for a later rewrite (for example to
  -- `DRAIN_BLOCKED`). Strict terminal failures, in particular
  -- `Failed/NODE_REMOVED`, stay untouched.
  AND (
      status NOT IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
      OR (
          status = 'Failed'
          AND COALESCE(error_code, '') != 'NODE_REMOVED'
          AND resource_kind = 'node'
          AND operation_type IN (
              'PauseNodeScheduling',
              'ResumeNodeScheduling',
              'DrainNode',
              'EnterMaintenance',
              'ExitMaintenance'
          )
      )
  )
  AND (
      (resource_kind = 'node' AND resource_id = $2)
      OR (
          resource_kind = 'vm'
          -- #1249: use the exact same effective dispatch node as claim/retry.
          -- InjectNmiVm, the VM network attachment operations, and
          -- RestoreSnapshot prefer their immutable accept-time
          -- dispatch_node_id; a NULL pin falls back through resource
          -- placement. Removing an old placement node must not touch a
          -- pinned operation, and removing its pinned node must terminalize
          -- queued work even after placement moved.
          AND "#,
    crate::effective_operation_node_sql!("operations"),
    r#" = $2
      )
      OR (
          LOWER(resource_kind) = 'volume'
          -- #1081/#1249: attach/detach and the pinned snapshot-family
          -- operations use the durable dispatch node recorded on the
          -- operation, not the volume's home node. Removal of that dispatch
          -- node must terminalize the queued operation; removal of the
          -- volume's home node must not.
          AND "#,
    crate::effective_operation_node_sql!("operations"),
    r#" = $2
      )
      OR (
          LOWER(resource_kind) = 'network'
          AND resource_id IN (SELECT network_id FROM networks WHERE node_id = $2)
      )
  )
"#
);

/// The queued Attach/Detach operations that removal will fail, captured
/// before the mass terminal write so their optimistic volume topology can be
/// reverted in the same transaction (review major 4). The predicate mirrors
/// [`FAIL_NODE_OPERATIONS_ON_REMOVAL_SQL`] restricted to volume topology
/// mutations, including #1081's dispatch-node target.
const FAILED_VOLUME_TOPOLOGY_OPS_ON_REMOVAL_SQL: &str = concat!(
    r#"
SELECT operation_id, operation_type, resource_id, desired_generation, correlation_id
FROM operations
WHERE operation_id != $1
  AND operation_type IN ('AttachVolume', 'DetachVolume')
  AND status NOT IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
  AND LOWER(resource_kind) = 'volume'
  AND "#,
    crate::effective_operation_node_sql!("operations"),
    r#" = $2
"#
);

type FailedVolumeTopologyOpRow = (String, String, String, Option<i64>, Option<String>);

/// The queued network attachment operations that removal will fail, captured
/// before the mass terminal write so their optimistic `vm_nic_desired_state`
/// row can be reverted in the same transaction. The predicate mirrors
/// [`FAIL_NODE_OPERATIONS_ON_REMOVAL_SQL`] restricted to VM network attachment
/// mutations, including their pinned dispatch node.
const FAILED_NETWORK_ATTACHMENT_OPS_ON_REMOVAL_SQL: &str = concat!(
    r#"
SELECT operation_id, correlation_id
FROM operations
WHERE operation_id != $1
  AND operation_type IN ('AttachNetwork', 'DetachNetwork', 'ReplaceNetworkAttachment')
  AND status NOT IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
  AND resource_kind = 'vm'
  AND "#,
    crate::effective_operation_node_sql!("operations"),
    r#" = $2
ORDER BY requested_at DESC, operation_id DESC
"#
);

/// #1213: the queued media/boot-order operations that removal will fail,
/// captured newest-first so their optimistic desired-state rows can be
/// reverted in the same transaction.
const FAILED_MEDIA_BOOT_OPS_ON_REMOVAL_SQL: &str = concat!(
    r#"
SELECT operation_id, correlation_id
FROM operations
WHERE operation_id != $1
  AND operation_type IN ('AttachIsoMedia', 'DetachIsoMedia', 'UpdateBootOrder')
  AND status NOT IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
  AND resource_kind = 'vm'
  AND "#,
    crate::effective_operation_node_sql!("operations"),
    r#" = $2
ORDER BY requested_at DESC, operation_id DESC
"#
);

/// The queued volume snapshot-family operations that removal will fail,
/// captured before the mass terminal write so each one's own
/// `volume_desired_state.snapshot_op` marker can be cleared in the same
/// transaction. Node removal is a terminalisation path that never reaches
/// the orchestrator's completion/failure arms; leaving the marker here would
/// make the volume permanently un-migratable (#988). RestoreVolume and
/// DeleteVolumeSnapshot honor their pinned dispatch node; SnapshotVolume
/// keeps the volume-home fallback.
const FAILED_VOLUME_SNAPSHOT_OPS_ON_REMOVAL_SQL: &str = concat!(
    r#"
SELECT operation_id, operation_type, resource_id, correlation_id
FROM operations
WHERE operation_id != $1
  AND operation_type IN ('SnapshotVolume', 'RestoreVolume', 'DeleteVolumeSnapshot')
  AND status NOT IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
  AND LOWER(resource_kind) = 'volume'
  AND "#,
    crate::effective_operation_node_sql!("operations"),
    r#" = $2
"#
);

const RUNNING_NODE_OPERATIONS_ON_REMOVAL_SQL: &str = concat!(
    r#"
SELECT operation_id
FROM operations
WHERE operation_id != $1
  AND status = 'Running'
  -- Stop intents are the removal workflow itself and are safe to leave
  -- running: they cannot start a VM.
  AND operation_type NOT IN ('StopVm', 'ForceStopVm')
  AND (
      (resource_kind = 'node' AND resource_id = $2)
      OR (
          resource_kind = 'vm'
          -- #1249: same effective dispatch node as the terminal write. A
          -- Running pinned operation is in flight on its pinned node even
          -- after the VM's placement moved elsewhere.
          AND "#,
    crate::effective_operation_node_sql!("operations"),
    r#" = $2
      )
      OR (
          LOWER(resource_kind) = 'volume'
          -- #1081/#1249: same effective dispatch node as the terminal write.
          AND "#,
    crate::effective_operation_node_sql!("operations"),
    r#" = $2
      )
      OR (
          LOWER(resource_kind) = 'network'
          AND resource_id IN (SELECT network_id FROM networks WHERE node_id = $2)
      )
  )
ORDER BY operation_id
"#
);

/// Core-managed nodes require the service to observe the terminal executor
/// outcome of every StopVm before tombstoning; a legacy stop intent is not a
/// sufficient barrier. The service performs that wait, and this transaction
/// -time guard closes the race where a stop is claimed after the service's
/// last poll. Legacy authority intentionally keeps the historical behavior
/// where stop intents do not block removal.
const ACTIVE_CORE_MANAGED_STOP_OPERATIONS_ON_REMOVAL_SQL: &str = r#"
SELECT o.operation_id
FROM operations o
WHERE o.operation_id != $1
  AND o.operation_type IN ('StopVm', 'ForceStopVm')
  AND o.status NOT IN (
      'Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict'
  )
  AND EXISTS (
      SELECT 1
      FROM node_inventory ni
      WHERE ni.node_id = $2
        AND ni.authority_mode = 'core-managed'
  )
  AND LOWER(o.resource_kind) = 'vm'
  AND (
      o.resource_id IN (SELECT vm_id FROM vm_desired_state WHERE target_node_id = $2)
      OR o.resource_id IN (SELECT vm_id FROM vm_observed_state WHERE node_id = $2)
      OR o.resource_id IN (SELECT vm_id FROM vms WHERE node_id = $2)
  )
ORDER BY o.operation_id
"#;

/// Core-managed tombstone fence for start/power intents that are newer than
/// the last terminal-successful StopVm for their VM.
///
/// The service's final poll is not atomic with the tombstone transaction. A
/// StartVm can be admitted (and even reach CP `Succeeded` on the submit ack)
/// after the service observed teardown proof but before this transaction.
/// Such a row must block removal: the Core executor may still create the VMM
/// after the submit-level ack. Because this query runs inside `BEGIN
/// IMMEDIATE`, an operation admitted first is visible here, while one that
/// arrives after the tombstone is refused by the live-node admission guard.
///
/// A StartVm row that predates a successful StopVm is only fenced when the
/// stop's generation is strictly newer. Core accepts equal generations, so
/// an equal-generation StartVm journaled before a direct-API StopVm can still
/// reach the executor after teardown and must keep blocking removal. A
/// removal-scoped StopVm reserves its generation at INSERT
/// (`DESIRED_GENERATION_AUTO`), strictly above every operation committed
/// before it, so the delayed older StartVm is rejected by Core's journaled-
/// generation fence even when the executor sees it only after teardown.
///
/// The join through `live_vms` mirrors `NODE_WORKLOADS_SQL`: a successfully
/// deleted VM no longer needs teardown proof. StopVm/ForceStopVm are excluded
/// because they cannot create a VMM; the stop barrier itself is checked by
/// `ACTIVE_CORE_MANAGED_STOP_OPERATIONS_ON_REMOVAL_SQL`.
const UNFENCED_CORE_MANAGED_START_POWER_ON_REMOVAL_SQL: &str = concat!(
    r#"
SELECT o.operation_id
FROM operations o
JOIN live_vms v ON v.vm_id = o.resource_id
WHERE o.operation_id != $1
  AND LOWER(o.resource_kind) = 'vm'
  -- #1249: resolve ownership through the same pinned dispatch node as
  -- claim/retry and the other removal guards. Removing the VM's moved
  -- placement node must not block on an operation pinned elsewhere, and
  -- removing the pinned node must not bypass the unfenced start/power fence
  -- while the Core executor may still act on that node.
  AND "#,
    crate::effective_operation_node_sql!("o"),
    r#" = $2
  AND EXISTS (
      SELECT 1
      FROM node_inventory ni
      WHERE ni.node_id = $2
        AND ni.authority_mode = 'core-managed'
  )
  AND o.operation_type NOT IN ('StopVm', 'ForceStopVm')
  AND (
      o.operation_type IN (
          'ApplyVmDesiredState',
          'CreateVm',
          'DeleteVm',
          'MigrateVm',
          'PauseVm',
          'PowerButtonVm',
          'RebootVm',
          'RecreateVm',
          'ResizeVm',
          'RestoreSnapshot',
          'ResumeVm',
          'StartVm'
      )
      OR o.operation_type = 'create'
  )
  AND NOT EXISTS (
      SELECT 1
      FROM operations stop
      WHERE LOWER(stop.resource_kind) = 'vm'
        AND stop.resource_id = o.resource_id
        AND stop.operation_type = 'StopVm'
        AND stop.status = 'Succeeded'
        AND stop.rowid > o.rowid
        -- Core accepts equal generations: a stop only fences a start/power
        -- intent whose generation is strictly older. NULL generations cannot
        -- be ordered and therefore leave the intent unfenced.
        AND stop.desired_generation > o.desired_generation
  )
ORDER BY o.operation_id
"#
);
const LATEST_REMOVAL_OPERATION_SQL: &str = r#"
SELECT operation_id
FROM operations
WHERE operation_type = 'RemoveNode'
  AND resource_kind = 'node'
  AND resource_id = $1
  AND status = 'Succeeded'
ORDER BY completed_at DESC, operation_id DESC
LIMIT 1
"#;

const INSERT_REMOVAL_REVOCATION_SQL: &str = r#"
INSERT INTO node_certificate_revocations (
    certificate_serial,
    node_id,
    reason,
    revoked_at,
    revoked_by,
    expires_at
)
VALUES (
    $1,
    $2,
    $3,
    strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch'),
    $5,
    NULL
)
ON CONFLICT (certificate_serial) DO NOTHING
"#;

/// Every serial the node row records: current and bounded-predecessor client
/// and server identities. Removal must deny all of them, not just the active
/// client serial.
const SELECT_NODE_REMOVAL_SERIALS_SQL: &str = r#"
SELECT certificate_serial, server_certificate_serial,
       previous_certificate_serial, previous_server_certificate_serial
FROM nodes
WHERE node_id = ?
"#;

/// Every serial ever issued to the node. A repeatedly rotated node holds
/// older, unexpired leaves that are neither current nor predecessor; removal
/// must deny those too or a superseded credential survives its node.
const SELECT_NODE_REMOVAL_ISSUED_SERIALS_SQL: &str = r#"
SELECT serial
FROM node_certificate_issued_serials
WHERE node_id = ?
ORDER BY issued_at, rowid
"#;

/// `(client, server, previous_client, previous_server)` as stored on the node
/// row for the removal transaction.
type RemovalSerials = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

const MARK_REMOVAL_OPERATION_SUCCEEDED_SQL: &str = r#"
UPDATE operations SET
    status = 'Succeeded',
    error_code = NULL,
    error_message = NULL,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $2 / 1000.0, 'unixepoch'),
    completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', $2 / 1000.0, 'unixepoch')
WHERE operation_id = $1
"#;

const UPDATE_NODE_MEMBERSHIP_SQL: &str = r#"
UPDATE nodes SET
    membership_state = $2,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch')
WHERE node_id = $1 AND removed_at IS NULL
"#;

async fn record_issued_certificate_serial_on(
    conn: &mut sqlx::SqliteConnection,
    node_id: &NodeId,
    serial: Option<&str>,
    kind: &str,
) -> Result<(), StoreError> {
    let Some(serial) = serial.map(str::trim).filter(|serial| !serial.is_empty()) else {
        return Ok(());
    };
    // The control plane enforces issued-serial uniqueness across nodes and
    // kinds (ADR-029 §3, ADR-056 §2) through checks in issuance transactions
    // because revocation is keyed by serial alone; no DB-level global unique
    // index is added. An exact retry of the same row is idempotent; any other
    // holder is a conflict.
    let existing: Option<(String, String)> = sqlx::query_as(
        "SELECT node_id, kind FROM node_certificate_issued_serials WHERE serial = ? LIMIT 1",
    )
    .bind(serial)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((existing_node, existing_kind)) = existing {
        if existing_node == node_id.as_str() && existing_kind == kind {
            return Ok(());
        }
        return Err(StoreError::Conflict {
            entity: "certificate_serial",
            id: serial.to_string(),
            reason: format!(
                "serial {serial} was already issued to node {existing_node} ({existing_kind}); \
                 refusing duplicate issuance"
            ),
        });
    }
    match sqlx::query(INSERT_ISSUED_CERTIFICATE_SERIAL_SQL)
        .bind(node_id.as_str())
        .bind(serial)
        .bind(kind)
        .bind(None::<&str>)
        .execute(&mut *conn)
        .await
    {
        Ok(_) => Ok(()),
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            Err(StoreError::Conflict {
                entity: "certificate_serial",
                id: serial.to_string(),
                reason: format!(
                    "serial {serial} was concurrently issued to another certificate identity; \
                     refusing duplicate issuance"
                ),
            })
        }
        Err(error) => Err(error.into()),
    }
}

fn validate_migration_serials(client_serial: &str, server_serial: &str) -> Result<(), StoreError> {
    if client_serial.trim().is_empty() || server_serial.trim().is_empty() {
        return Err(StoreError::InvalidConfiguration {
            reason: "migration certificate serials must not be empty".into(),
        });
    }
    if client_serial.trim() == server_serial.trim() {
        return Err(StoreError::InvalidConfiguration {
            reason: "migration client and server serials must be distinct".into(),
        });
    }
    Ok(())
}

async fn record_issued_migration_serials_on(
    conn: &mut sqlx::SqliteConnection,
    node_id: &NodeId,
    client_serial: &str,
    server_serial: &str,
) -> Result<(), StoreError> {
    record_issued_certificate_serial_on(conn, node_id, Some(client_serial), "client").await?;
    record_issued_certificate_serial_on(conn, node_id, Some(server_serial), "server").await?;
    Ok(())
}

pub(crate) async fn record_issued_migration_serials_on_conn(
    conn: &mut sqlx::SqliteConnection,
    node_id: &str,
    client_serial: &str,
    server_serial: &str,
) -> Result<(), StoreError> {
    let node_id = NodeId::new(node_id).map_err(|error| StoreError::InvalidConfiguration {
        reason: format!("invalid node id while recording migration serials: {error}"),
    })?;
    record_issued_migration_serials_on(conn, &node_id, client_serial, server_serial).await
}

fn validate_migration_tls_metadata_for_node(
    node_id: &NodeId,
    metadata: &IssuedMigrationTlsMetadata,
) -> Result<(), StoreError> {
    validate_issued_migration_tls_metadata(metadata)?;
    if metadata.node_id != node_id.as_str() {
        return Err(StoreError::InvalidConfiguration {
            reason: format!(
                "issued migration TLS metadata is bound to node {}, not {node_id}",
                metadata.node_id
            ),
        });
    }
    Ok(())
}

#[derive(Clone)]
pub struct NodeRepository {
    pool: StorePool,
}

impl NodeRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    pub async fn upsert_node(&self, input: &NodeUpsertInput) -> Result<(), StoreError> {
        self.upsert_node_with_credential(input, None)
            .await
            .map(|_| ())
    }

    /// Upsert a node and, when supplied, atomically issue/rotate its per-node
    /// agent credential in the same transaction (#1054). A re-enrollment
    /// retires the previous active credential row, so the response's credential
    /// is the only one accepted from then on.
    pub async fn upsert_node_with_credential(
        &self,
        input: &NodeUpsertInput,
        prepared_credential: Option<&PreparedNodeAgentCredential>,
    ) -> Result<Option<IssuedNodeAgentCredential>, StoreError> {
        let mut tx = self.pool.begin().await?;
        self.upsert_node_on(&mut tx, input).await?;
        let issued_credential = match prepared_credential {
            Some(prepared) => {
                if prepared.node_id != input.node_id.as_str() {
                    tx.rollback().await?;
                    return Err(StoreError::InvalidConfiguration {
                        reason: format!(
                            "prepared node agent credential is bound to node {}, not {}",
                            prepared.node_id, input.node_id
                        ),
                    });
                }
                Some(
                    issue_or_rotate_node_agent_credential_on(&mut tx, prepared, Some("enrollment"))
                        .await?,
                )
            }
            None => None,
        };
        tx.commit().await?;
        Ok(issued_credential)
    }

    /// Transaction-participating node upsert plus issued-serial history write.
    /// Callers own the transaction and can fold this into a larger atomic
    /// mutation (for example `commit_enrollment`).
    pub(crate) async fn upsert_node_on(
        &self,
        conn: &mut sqlx::SqliteConnection,
        input: &NodeUpsertInput,
    ) -> Result<(), StoreError> {
        let endpoint = EndpointBinding::from_upsert(input)?;
        let result = sqlx::query(UPSERT_NODE_SQL)
            .bind(input.node_id.as_str())
            .bind(&input.hostname)
            .bind(&input.display_name)
            .bind(&input.certificate_serial)
            .bind(&input.agent_version)
            .bind(&input.control_plane_version)
            .bind(input.enrolled_unix_ms)
            .bind(input.last_seen_unix_ms)
            .bind(endpoint.transport)
            .bind(endpoint.address)
            .bind(endpoint.port)
            .bind(endpoint.advertise_addr)
            .bind(endpoint.reported)
            .bind(&input.server_certificate_serial)
            .execute(&mut *conn)
            .await?;
        if result.rows_affected() == 0 {
            // The only reason the upsert is a no-op is the tombstone guard:
            // a removed node id must never be resurrected (ADR-030 §3).
            return Err(StoreError::Conflict {
                entity: "node",
                id: input.node_id.to_string(),
                reason: "node id is a tombstone; re-enroll with a new node_id".into(),
            });
        }
        // Enrollment issues both identities; record them in the same
        // transaction as the node row so history can never lag the active
        // serials. A re-enrollment writes a new lineage but never deletes the
        // previous lineage's history rows (containment still covers them).
        record_issued_certificate_serial_on(
            conn,
            &input.node_id,
            input.certificate_serial.as_deref(),
            "client",
        )
        .await?;
        record_issued_certificate_serial_on(
            conn,
            &input.node_id,
            input.server_certificate_serial.as_deref(),
            "server",
        )
        .await?;
        Ok(())
    }

    pub async fn ensure_node_record(
        &self,
        node_id: &NodeId,
        hostname: Option<&str>,
        display_name: Option<&str>,
        seen_unix_ms: i64,
    ) -> Result<(), StoreError> {
        let fallback = node_id.as_str();
        let result = sqlx::query(ENSURE_NODE_RECORD_SQL)
            .bind(fallback)
            .bind(hostname.unwrap_or(fallback))
            .bind(display_name.unwrap_or(fallback))
            .bind(seen_unix_ms)
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            // A late report from a tombstoned node must be refused as unknown
            // so the caller surfaces NODE_NOT_FOUND instead of acknowledging
            // evidence for a node that no longer exists.
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            });
        }
        Ok(())
    }

    /// Refresh the denormalized `nodes.agent_version` that the node API and
    /// the cluster summary read as the node's running version.
    ///
    /// Enrollment is the only other writer, so an in-place package upgrade
    /// used to leave the node row reporting the version installed at
    /// enrollment even after the agent came back on the new release. The
    /// agent reports its service versions periodically
    /// (`ReportServiceVersions`); that report is the authoritative "what is
    /// running now" signal and must update this row.
    ///
    /// The `WHERE` clause avoids a redundant write when the reported version
    /// is unchanged. (`ensure_node_record` still refreshes `last_seen_at` on
    /// every report; this method does not touch a row it has nothing to
    /// change.)
    pub async fn refresh_agent_version(
        &self,
        node_id: &NodeId,
        agent_version: &str,
        reported_unix_ms: i64,
    ) -> Result<(), StoreError> {
        sqlx::query(UPDATE_NODE_AGENT_VERSION_SQL)
            .bind(node_id.as_str())
            .bind(agent_version)
            .bind(reported_unix_ms)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Whether a live (non-tombstoned) node record exists. The monitoring
    /// ingest path checks this before accepting a batch (an unenrolled or
    /// removed node gets a typed rejection, never an auto-created record —
    /// unlike [`Self::ensure_node_record`] on the state-report path, telemetry
    /// batches must not manufacture inventory or update a removed node).
    pub async fn node_exists(&self, node_id: &NodeId) -> Result<bool, StoreError> {
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM nodes WHERE node_id = ? AND removed_at IS NULL LIMIT 1",
        )
        .bind(node_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        Ok(exists.is_some())
    }

    /// Read the learned endpoint advertisement for a live node (ADR-029 §4).
    ///
    /// The returned transport is the persisted advertisement, not a resolved
    /// dial target: callers use [`NodeTransportRecord::resolved_transport`] to
    /// fall back to Unix when no complete TCP endpoint has been learned. A
    /// missing or tombstoned row is [`StoreError::NotFound`].
    pub async fn get_node_transport(
        &self,
        node_id: &NodeId,
    ) -> Result<NodeTransportRecord, StoreError> {
        sqlx::query_as::<_, NodeTransportRecord>(SELECT_NODE_TRANSPORT_SQL)
            .bind(node_id.as_str())
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            })
    }

    /// Whether the live node row's **current** node-client or node-server
    /// serial appears in `node_certificate_revocations` (ADR-029 §3).
    ///
    /// This is the durable state dispatch and placement must consult: the
    /// denylist protects the mTLS handshake, but a contained node whose
    /// current serial is revoked must also be refused before the control plane
    /// tries to dial it, and must not be a placement target. Both serials are
    /// compared in the query itself, so there is no per-serial N+1.
    ///
    /// A missing or tombstoned row is [`StoreError::NotFound`]; an existing row
    /// with neither serial recorded is `identity_revoked = false` (there is
    /// nothing to match in the denylist).
    pub async fn get_identity_revocation_state(
        &self,
        node_id: &NodeId,
    ) -> Result<NodeIdentityRevocationState, StoreError> {
        sqlx::query_as::<_, NodeIdentityRevocationState>(SELECT_NODE_IDENTITY_REVOCATION_SQL)
            .bind(node_id.as_str())
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            })
    }

    pub async fn upsert_inventory(&self, input: &NodeInventoryInput) -> Result<(), StoreError> {
        let endpoint = EndpointBinding::from_inventory(input)?;
        if !endpoint.reported {
            // No advertisement in this report: leave the persisted endpoint and
            // its generation untouched (the single-host Unix path is
            // byte-identical to before this slice).
            let mut conn = self.pool.acquire().await?;
            return self.upsert_inventory_on(&mut conn, input).await;
        }

        // An advertised endpoint and the inventory row it arrived with commit
        // together, so a failed inventory write cannot leave the dial target
        // fenced ahead of the report that justified it.
        let mut tx = self.pool.begin().await?;
        self.apply_endpoint_update_on(&mut tx, input, &endpoint)
            .await?;
        self.upsert_inventory_on(&mut tx, input).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Transaction-participating enrollment inventory write: applies the
    /// advertised endpoint fence (when one was reported) and upserts the
    /// inventory row on the caller's connection.
    pub(crate) async fn upsert_inventory_with_endpoint_on(
        &self,
        conn: &mut sqlx::SqliteConnection,
        input: &NodeInventoryInput,
    ) -> Result<(), StoreError> {
        let endpoint = EndpointBinding::from_inventory(input)?;
        if endpoint.reported {
            self.apply_endpoint_update_on(conn, input, &endpoint)
                .await?;
        }
        self.upsert_inventory_on(conn, input).await
    }

    async fn apply_endpoint_update_on(
        &self,
        conn: &mut sqlx::SqliteConnection,
        input: &NodeInventoryInput,
        endpoint: &EndpointBinding<'_>,
    ) -> Result<(), StoreError> {
        sqlx::query(UPDATE_NODE_ENDPOINT_SQL)
            .bind(input.node_id.as_str())
            .bind(endpoint.transport)
            .bind(endpoint.address)
            .bind(endpoint.port)
            .bind(endpoint.advertise_addr)
            .bind(input.reported_unix_ms)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    async fn upsert_inventory_on(
        &self,
        conn: &mut sqlx::SqliteConnection,
        input: &NodeInventoryInput,
    ) -> Result<(), StoreError> {
        sqlx::query(UPSERT_NODE_INVENTORY_SQL)
            .bind(input.node_id.as_str())
            .bind(&input.architecture)
            .bind(&input.kernel_version)
            .bind(&input.os_release)
            .bind(input.cpu_count)
            .bind(input.memory_bytes)
            .bind(input.disk_bytes)
            .bind(&input.cloud_hypervisor_version)
            .bind(&input.chv_agent_version)
            .bind(&input.chv_stord_version)
            .bind(&input.chv_nwd_version)
            .bind(&input.host_bundle_version)
            .bind(&input.inventory_status)
            .bind(&input.storage_classes)
            .bind(&input.network_capabilities)
            .bind(&input.labels)
            .bind(&input.hypervisor_capabilities)
            .bind(&input.authority_mode)
            .bind(input.legacy_copy_replay_v1)
            .bind(input.reported_unix_ms)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// The node's last reported authority mode (#378): `None` when the
    /// node has no inventory row or has never reported a mode. Accept-time
    /// policy checks compare against
    /// [`AUTHORITY_MODE_CORE_MANAGED`] and fail OPEN on every other
    /// value — the agent's fail-closed dispatch remains the enforcement.
    pub async fn get_authority_mode(&self, node_id: &NodeId) -> Result<Option<String>, StoreError> {
        let mode = sqlx::query_scalar::<_, Option<String>>(
            "SELECT authority_mode FROM node_inventory WHERE node_id = ?",
        )
        .bind(node_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        Ok(mode.flatten())
    }

    /// The node's last reported legacy-copy replay capability (#959).
    ///
    /// `false` when the node has no inventory row or reported the field as
    /// absent/false. This is the capability half of the negotiation; the
    /// dispatch side (setting `x-chv-legacy-copy-replay: 1`) is gated on it
    /// in a later change, so an old agent is never opted in.
    pub async fn get_legacy_copy_replay_v1(&self, node_id: &NodeId) -> Result<bool, StoreError> {
        let reported = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT legacy_copy_replay_v1 FROM node_inventory WHERE node_id = ?",
        )
        .bind(node_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        Ok(reported.flatten().unwrap_or(0) != 0)
    }

    /// Replace the node's durable compatibility feature capability report.
    ///
    /// ADR-053 O2a: `ServiceVersions.feature_capabilities` is persisted
    /// separately from periodic inventory so a version report can update it
    /// without touching the inventory row. An empty report deletes any prior
    /// row, withdrawing stale advertisements; callers must match tokens
    /// exactly and fail closed when the row/JSON is absent or malformed.
    pub async fn set_feature_capabilities(
        &self,
        node_id: &NodeId,
        capabilities: &[String],
        reported_unix_ms: i64,
    ) -> Result<(), StoreError> {
        let mut conn = self.pool.acquire().await?;
        self.set_feature_capabilities_on(&mut conn, node_id, capabilities, reported_unix_ms)
            .await
    }

    pub(crate) async fn set_feature_capabilities_on(
        &self,
        conn: &mut sqlx::SqliteConnection,
        node_id: &NodeId,
        capabilities: &[String],
        reported_unix_ms: i64,
    ) -> Result<(), StoreError> {
        if capabilities.is_empty() {
            sqlx::query("DELETE FROM node_feature_capabilities WHERE node_id = ?")
                .bind(node_id.as_str())
                .execute(&mut *conn)
                .await?;
            return Ok(());
        }
        let encoded = serde_json::to_string(capabilities).map_err(|error| {
            StoreError::InvalidConfiguration {
                reason: format!(
                    "failed to serialize feature capabilities for node {node_id}: {error}"
                ),
            }
        })?;
        sqlx::query(
            r#"
            INSERT INTO node_feature_capabilities (node_id, capabilities_json, updated_at)
            VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%SZ', ?3 / 1000.0, 'unixepoch'))
            ON CONFLICT (node_id) DO UPDATE SET
                capabilities_json = EXCLUDED.capabilities_json,
                updated_at = EXCLUDED.updated_at
            "#,
        )
        .bind(node_id.as_str())
        .bind(encoded)
        .bind(reported_unix_ms)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Read the node's durable compatibility feature capability report.
    ///
    /// Missing rows and malformed/absent stored JSON return an empty list so
    /// every capability-gated admission fails closed. A node with no
    /// inventory row or an older agent that never reported capabilities also
    /// returns empty.
    pub async fn get_feature_capabilities(
        &self,
        node_id: &NodeId,
    ) -> Result<Vec<String>, StoreError> {
        let blob = sqlx::query_scalar::<_, Option<String>>(
            "SELECT capabilities_json FROM node_feature_capabilities WHERE node_id = ?",
        )
        .bind(node_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        Ok(blob
            .flatten()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default())
    }

    /// Exact-token membership check over the durable capability report.
    pub async fn has_feature_capability(
        &self,
        node_id: &NodeId,
        capability: &str,
    ) -> Result<bool, StoreError> {
        Ok(self
            .get_feature_capabilities(node_id)
            .await?
            .iter()
            .any(|advertised| advertised == capability))
    }

    /// Transaction-bound exact-token membership check over the durable
    /// capability report (BFF create/update preflight inside the same
    /// `BEGIN IMMEDIATE` transaction). Missing/malformed rows fail closed.
    pub async fn has_feature_capability_on(
        conn: &mut sqlx::SqliteConnection,
        node_id: &NodeId,
        capability: &str,
    ) -> Result<bool, StoreError> {
        let blob = sqlx::query_scalar::<_, Option<String>>(
            "SELECT capabilities_json FROM node_feature_capabilities WHERE node_id = ?",
        )
        .bind(node_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        let capabilities = blob
            .flatten()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default();
        Ok(capabilities
            .iter()
            .any(|advertised| advertised == capability))
    }

    /// The node's last reported storage classes (#379 DP4): parsed from
    /// the `node_inventory.storage_classes` JSON column (the enrollment
    /// and inventory paths serialize the proto's repeated string as a
    /// JSON array of strings). EMPTY when the node has no inventory row,
    /// never reported classes, or the stored blob is not a JSON array of
    /// strings — the #379 accept-time check fails OPEN on empty, exactly
    /// like [`get_authority_mode`]'s `None` (the agent-side open remains
    /// the enforcement boundary).
    pub async fn get_storage_classes(&self, node_id: &NodeId) -> Result<Vec<String>, StoreError> {
        let mut conn = self.pool.acquire().await?;
        Self::get_storage_classes_on(&mut conn, node_id).await
    }

    pub(crate) async fn get_storage_classes_on(
        conn: &mut sqlx::SqliteConnection,
        node_id: &NodeId,
    ) -> Result<Vec<String>, StoreError> {
        let blob = sqlx::query_scalar::<_, Option<String>>(
            "SELECT storage_classes FROM node_inventory WHERE node_id = ?",
        )
        .bind(node_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        Ok(blob
            .flatten()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default())
    }

    /// The #379 DP4 accept-time node-capability check, as ONE shared
    /// composition so its two callers cannot drift: the node's
    /// advertised classes ([`Self::get_storage_classes`]) must cover
    /// `requested` (`None` = classless = `local`), compared through the
    /// shared DP3-normalizing predicate
    /// (`chv_hypervisor_api::resources::node_offers_storage_class`).
    ///
    /// Returns `Ok(None)` to ACCEPT — a definite match, or the fail-open
    /// edge: a node that never reported classes (empty list) must never
    /// reject (the agent's open and stord's own backend validation
    /// remain the enforcement backstop). Returns `Ok(Some(reason))` only
    /// on the definite mismatch; the caller maps the reason to its own
    /// 400 shape. Callers must invoke this BEFORE any journaling: a
    /// rejection leaves no rows behind.
    ///
    /// Both accept-time surfaces live on this one implementation: the
    /// lifecycle service's RPC surface (`ensure_node_offers_storage_class`)
    /// and the BFF's `POST /v1/vms` create handler — the production
    /// create path, wired in the #512 second-pass follow-up (the RPC
    /// surface has no production caller, so the BFF must not re-derive
    /// the decision).
    pub async fn node_storage_class_rejection(
        &self,
        node_id: &NodeId,
        requested: Option<&str>,
        surface: &str,
    ) -> Result<Option<String>, StoreError> {
        let advertised = self.get_storage_classes(node_id).await?;
        Ok(
            match chv_hypervisor_api::resources::node_offers_storage_class(&advertised, requested) {
                Some(false) => Some(format!(
                    "node {} does not offer storage class {} (advertised: {}) for {}",
                    node_id,
                    requested.unwrap_or(chv_hypervisor_api::resources::DEFAULT_BACKEND_CLASS),
                    advertised.join(", "),
                    surface,
                )),
                // Some(true): definite match. None: the node never
                // reported classes — fail OPEN (see above).
                Some(true) | None => None,
            },
        )
    }

    /// E07.2b: the `nfs`-class placement gate. `None` = the node may host
    /// an `nfs` volume now; `Some(reason)` = refuse with a greppable code
    /// prefix (`NFS_FACTS_STALE` / `NFS_EXPORT_UNMOUNTED`).
    ///
    /// Deliberately FAIL-CLOSED — the opposite of
    /// [`Self::node_storage_class_rejection`]'s `None => allow`. An
    /// `nfs` volume on a node whose mount facts are missing, stale,
    /// ineligible, or no longer advertised would silently become a
    /// directory on the root filesystem (ADR-031 §1.1/§2), so every
    /// unknown is a refusal.
    pub async fn node_nfs_placement_rejection(
        &self,
        node_id: &NodeId,
        surface: &str,
    ) -> Result<Option<String>, StoreError> {
        let mut conn = self.pool.acquire().await?;
        Self::node_nfs_placement_rejection_on(&mut conn, node_id, surface).await
    }

    /// [`Self::node_nfs_placement_rejection`] on an existing connection,
    /// so a caller inside a `BEGIN IMMEDIATE` transaction (the BFF create
    /// routes) reads the facts on that same connection rather than
    /// deadlocking a one-connection pool. The decision is identical.
    pub async fn node_nfs_placement_rejection_on(
        conn: &mut sqlx::SqliteConnection,
        node_id: &NodeId,
        surface: &str,
    ) -> Result<Option<String>, StoreError> {
        let now_ms = chv_common::now_unix_ms();
        let Some(record) = NfsMountRepository::get_on(conn, node_id).await? else {
            return Ok(Some(format!(
                "NFS_FACTS_STALE: node {node_id} has no NFS mount report for {surface}"
            )));
        };
        if !record.is_fresh(now_ms, NFS_MOUNT_STALE_AFTER_MS) {
            let age = if record.validated_unix_ms > now_ms {
                format!(
                    "timestamp is {} ms in the future",
                    record.validated_unix_ms - now_ms
                )
            } else {
                format!(
                    "last validated {} ms ago",
                    now_ms - record.validated_unix_ms
                )
            };
            return Ok(Some(format!(
                "NFS_FACTS_STALE: node {node_id} NFS facts are stale for {surface}: {age} (bound {NFS_MOUNT_STALE_AFTER_MS} ms)"
            )));
        }
        if !record.is_eligible() {
            return Ok(Some(format!(
                "NFS_EXPORT_UNMOUNTED: node {node_id} NFS export is not usable for {surface}: status={} writable={} sparse_capable={}",
                record.status.as_str(),
                record.writable,
                record.sparse_capable,
            )));
        }
        // E07 `NFS_UID_MISMATCH`: the same export must present the same
        // numeric `chv` identity on every eligible host. A divergent node
        // is refused here (create/attach/migration preflight all route
        // through this gate); the row itself stays eligible so the
        // operator can repair one host without deleting facts.
        let rows = NfsMountRepository::list_on(conn).await?;
        if let Some(reason) =
            crate::nfs_mounts::nfs_uid_mismatch(&record, &rows, now_ms, NFS_MOUNT_STALE_AFTER_MS)
        {
            return Ok(Some(reason));
        }
        let advertised = Self::get_storage_classes_on(conn, node_id).await?;
        if !advertised.iter().any(|class| class == "nfs") {
            return Ok(Some(format!(
                "NFS_FACTS_STALE: node {node_id} does not advertise storage class nfs for {surface} (advertised: {})",
                advertised.join(", ")
            )));
        }
        Ok(None)
    }

    /// Append a version-history row.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the append and the outbox enqueue share one transaction, so
    /// the evidence commits with the mutation or not at all. Enrollment
    /// passes it only when this is its final fail-closed write (a node that
    /// reports no fabric identity); every other caller passes `None` and
    /// keeps the original autocommit statement.
    pub async fn append_version(
        &self,
        input: &NodeVersionInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                self.append_version_on(&mut conn, input).await
            }
            Some(audit) => {
                let mut tx = self.pool.begin().await?;
                self.append_version_on(&mut tx, input).await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    pub(crate) async fn append_version_on(
        &self,
        conn: &mut sqlx::SqliteConnection,
        input: &NodeVersionInput,
    ) -> Result<(), StoreError> {
        sqlx::query(INSERT_NODE_VERSION_SQL)
            .bind(input.node_id.as_str())
            .bind(&input.component_name)
            .bind(&input.version)
            .bind(&input.source)
            .bind(input.reported_unix_ms)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Apply a node desired-state fragment, preserving the existing
    /// scheduling/drain policy columns.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the patch and the outbox enqueue share one transaction,
    /// so the evidence commits with the desired-state write or not at
    /// all.
    pub async fn set_state_preserving_policy(
        &self,
        input: &NodeStatePatchInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                Self::set_state_preserving_policy_on(&mut conn, input).await
            }
            Some(audit) => {
                let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
                Self::set_state_preserving_policy_on(&mut tx, input).await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    async fn set_state_preserving_policy_on(
        conn: &mut sqlx::SqliteConnection,
        input: &NodeStatePatchInput,
    ) -> Result<(), StoreError> {
        let incoming = generation_to_i64(input.desired_generation)?;
        let result = sqlx::query(PATCH_NODE_STATE_PRESERVING_POLICY_SQL)
            .bind(input.node_id.as_str())
            .bind(incoming)
            .bind(input.desired_state.as_str())
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(&input.state_reason)
            .bind(input.requested_unix_ms)
            .execute(&mut *conn)
            .await?;
        if result.rows_affected() == 0 {
            return Err(Self::node_patch_refused_on(conn, input.node_id.as_str(), incoming).await?);
        }
        Ok(())
    }

    /// Pause or resume a node's scheduling.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the patch and the outbox enqueue share one transaction,
    /// so the evidence commits with the scheduling change or not at all.
    /// Every other caller passes `None` and keeps the original autocommit
    /// statement.
    pub async fn set_scheduling_paused(
        &self,
        input: &NodeSchedulingPatchInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                Self::set_scheduling_paused_on(&mut conn, input).await
            }
            Some(audit) => {
                let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
                Self::set_scheduling_paused_on(&mut tx, input).await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    async fn set_scheduling_paused_on(
        conn: &mut sqlx::SqliteConnection,
        input: &NodeSchedulingPatchInput,
    ) -> Result<(), StoreError> {
        let incoming = generation_to_i64(input.desired_generation)?;
        let result = sqlx::query(PATCH_NODE_SCHEDULING_SQL)
            .bind(input.node_id.as_str())
            .bind(incoming)
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(input.scheduling_paused)
            .bind(input.requested_unix_ms)
            .execute(&mut *conn)
            .await?;

        if result.rows_affected() == 0 {
            return Err(Self::node_patch_refused_on(conn, input.node_id.as_str(), incoming).await?);
        }

        Ok(())
    }

    /// Explain a zero-row node desired-state patch: a missing or tombstoned
    /// node is `NotFound`, while a live node whose durable generation is
    /// already at or above the incoming value is `StaleGeneration`.
    async fn node_patch_refused_on(
        conn: &mut sqlx::SqliteConnection,
        node_id: &str,
        incoming: i64,
    ) -> Result<StoreError, StoreError> {
        let row: Option<(Option<String>, Option<i64>)> = sqlx::query_as(
            "SELECT n.removed_at, nds.desired_generation \
             FROM nodes n \
             LEFT JOIN node_desired_state nds ON nds.node_id = n.node_id \
             WHERE n.node_id = ?",
        )
        .bind(node_id)
        .fetch_optional(&mut *conn)
        .await?;
        Ok(match row {
            Some((None, Some(current))) if current >= incoming => StoreError::StaleGeneration {
                entity: "node",
                id: node_id.to_string(),
                incoming,
            },
            Some((None, None)) => StoreError::NotFound {
                entity: "node_desired_state",
                id: node_id.to_string(),
            },
            _ => StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            },
        })
    }

    /// Record a node's drain intent.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the patch and the outbox enqueue share one transaction,
    /// so the evidence commits with the drain intent or not at all.
    pub async fn set_drain_intent(
        &self,
        input: &NodeDrainIntentInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                Self::set_drain_intent_on(&mut conn, input).await
            }
            Some(audit) => {
                let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
                Self::set_drain_intent_on(&mut tx, input).await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    async fn set_drain_intent_on(
        conn: &mut sqlx::SqliteConnection,
        input: &NodeDrainIntentInput,
    ) -> Result<(), StoreError> {
        let incoming = generation_to_i64(input.desired_generation)?;
        let result = sqlx::query(PATCH_NODE_DRAIN_INTENT_SQL)
            .bind(input.node_id.as_str())
            .bind(incoming)
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(input.allow_workload_stop)
            .bind(input.requested_unix_ms)
            .execute(&mut *conn)
            .await?;
        if result.rows_affected() == 0 {
            return Err(Self::node_patch_refused_on(conn, input.node_id.as_str(), incoming).await?);
        }
        Ok(())
    }

    /// Read the certificate serial currently recorded for a live node.
    ///
    /// A missing or tombstoned node row is a [`StoreError::NotFound`]; an
    /// existing legacy row whose `certificate_serial` is `NULL` is `Ok(None)`
    /// so callers can fail closed with an operator-actionable message instead
    /// of guessing a serial or silently bootstrapping one (#661).
    pub async fn get_certificate_serial(
        &self,
        node_id: &NodeId,
    ) -> Result<Option<String>, StoreError> {
        let serial = sqlx::query_scalar::<_, Option<String>>(
            "SELECT certificate_serial FROM nodes WHERE node_id = ? AND removed_at IS NULL",
        )
        .bind(node_id.as_str())
        .fetch_optional(&self.pool)
        .await?;

        match serial {
            Some(serial) => Ok(serial),
            None => Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            }),
        }
    }

    /// Read both certificate serials recorded for a live node (ADR-029 §3).
    ///
    /// A missing or tombstoned node row is [`StoreError::NotFound`]. Either
    /// serial may be `None` on a legacy row; the node-server serial is `None`
    /// until E01.3a-2 issues that identity.
    pub async fn get_certificate_serials(
        &self,
        node_id: &NodeId,
    ) -> Result<NodeCertificateSerials, StoreError> {
        let row = sqlx::query_as::<_, NodeCertificateSerials>(
            "SELECT node_id, certificate_serial, server_certificate_serial, \
                    previous_certificate_serial, previous_server_certificate_serial, \
                    previous_certificate_proof_expires_at \
             FROM nodes WHERE node_id = ? AND removed_at IS NULL",
        )
        .bind(node_id.as_str())
        .fetch_optional(&self.pool)
        .await?;

        row.ok_or_else(|| StoreError::NotFound {
            entity: "node",
            id: node_id.to_string(),
        })
    }

    /// Record the public serials of a migration client/server leaf pair issued
    /// to a live node (ADR-056 §2). Serials share the existing append-only
    /// issuance history and revocation denylist with node identities, so node
    /// removal and explicit revocation contain migration leaves without a
    /// schema change.
    pub async fn record_issued_migration_serials(
        &self,
        node_id: &NodeId,
        client_serial: &str,
        server_serial: &str,
    ) -> Result<(), StoreError> {
        validate_migration_serials(client_serial, server_serial)?;
        let mut tx = self.pool.begin().await?;
        let live: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM nodes WHERE node_id = ? AND removed_at IS NULL")
                .bind(node_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        if live.is_none() {
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            });
        }
        record_issued_migration_serials_on(&mut tx, node_id, client_serial, server_serial).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Every serial ever issued to a node, in issuance order.
    ///
    /// Used by the compromise-revocation containment path and by operators
    /// auditing a node's credential lineage. Rows are never removed by
    /// re-enrollment or rotation; retention is at least the 90-day certificate
    /// lifetime and currently indefinite.
    pub async fn list_issued_certificate_serials(
        &self,
        node_id: &NodeId,
    ) -> Result<Vec<IssuedNodeCertificateSerial>, StoreError> {
        let rows =
            sqlx::query_as::<_, IssuedNodeCertificateSerial>(SELECT_ISSUED_CERTIFICATE_SERIALS_SQL)
                .bind(node_id.as_str())
                .fetch_all(&self.pool)
                .await?;
        Ok(rows)
    }

    /// Every serial ever issued by the control plane across all nodes.
    ///
    /// Used by certificate issuance to avoid minting a serial that already
    /// belongs to an issued leaf in the shared revocation history; a serial
    /// collision would make revocation and audit attribution ambiguous.
    pub async fn list_all_issued_certificate_serials(&self) -> Result<Vec<String>, StoreError> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT serial FROM node_certificate_issued_serials ORDER BY serial",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Atomically rotate a node's certificate serials.
    ///
    /// Returns `Ok(true)` when the conditional update matched (exactly one
    /// row changed), `Ok(false)` when the stored node-client serial no longer
    /// equals `expected_client_serial` (a concurrent rotation won the race) or
    /// the node row no longer exists/is tombstoned. Callers MUST treat
    /// `Ok(false)` as "do not hand out the newly issued certificate" — see
    /// `EnrollmentServiceImplementation`.
    ///
    /// `new_server_serial` is `Some` when E01.3a-2 has issued a node-server
    /// identity; both columns then change in one statement. `None` preserves
    /// any existing server serial (the client-only path used before the issuer
    /// can mint the second certificate).
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the rotation and the outbox enqueue share one transaction —
    /// but only when the compare-and-swap matched: a lost race commits
    /// neither the rotation nor its evidence (the adapter then records the
    /// failed request on the direct path).
    pub async fn rotate_certificate_serials(
        &self,
        node_id: &NodeId,
        expected_client_serial: &str,
        new_client_serial: &str,
        new_server_serial: Option<&str>,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<bool, StoreError> {
        self.rotate_certificate_serials_with_proof(
            node_id,
            expected_client_serial,
            expected_client_serial,
            new_client_serial,
            new_server_serial,
            audit,
        )
        .await
    }

    /// Rotate with the serial the peer actually presented as proof.
    ///
    /// The compare-and-swap still runs against `expected_client_serial` (the
    /// current invariant), but the proof may be the immediately previous
    /// issued serial when a prior rotation committed and its response was
    /// lost. That predecessor proof is **single-use** and only valid while
    /// `previous_certificate_proof_expires_at` is in the future: a successful
    /// rotation consumes it and records the displaced current serial as the
    /// next predecessor. Replaying the same superseded serial therefore
    /// cannot mint again, and the live credential displaced by a recovery
    /// rotation can still rotate instead of being locked out.
    ///
    /// The store never keeps more than one predecessor and never makes it the
    /// CAS target: only the current serial can commit. A revoked proof serial
    /// is rejected by the caller and by the `NOT EXISTS` guard on the current
    /// serial.
    pub async fn rotate_certificate_serials_with_proof(
        &self,
        node_id: &NodeId,
        expected_client_serial: &str,
        presented_client_serial: &str,
        new_client_serial: &str,
        new_server_serial: Option<&str>,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<bool, StoreError> {
        Ok(self
            .rotate_certificate_serials_with_proof_and_credential(
                node_id,
                expected_client_serial,
                presented_client_serial,
                new_client_serial,
                new_server_serial,
                None,
                audit,
            )
            .await?
            .rotated)
    }

    /// Rotate certificate serials and, when supplied, issue/rotate the node's
    /// per-node agent credential in the same transaction (#1054). A lost CAS
    /// rolls back everything: neither new serials nor a new credential exist.
    #[allow(clippy::too_many_arguments)]
    pub async fn rotate_certificate_serials_with_proof_and_credential(
        &self,
        node_id: &NodeId,
        expected_client_serial: &str,
        presented_client_serial: &str,
        new_client_serial: &str,
        new_server_serial: Option<&str>,
        prepared_credential: Option<&PreparedNodeAgentCredential>,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeCredentialRotationOutcome, StoreError> {
        self.rotate_certificate_serials_with_proof_credential_and_migration(
            node_id,
            expected_client_serial,
            presented_client_serial,
            new_client_serial,
            new_server_serial,
            prepared_credential,
            audit,
            None,
        )
        .await
    }

    /// Rotate certificate serials, optional node-agent credential, and an
    /// optional migration client/server leaf serial pair in one transaction
    /// (ADR-056 §2). A lost CAS rolls back everything: neither new node serials,
    /// the credential, nor migration issuance history are committed.
    #[allow(clippy::too_many_arguments)]
    pub async fn rotate_certificate_serials_with_proof_credential_and_migration(
        &self,
        node_id: &NodeId,
        expected_client_serial: &str,
        presented_client_serial: &str,
        new_client_serial: &str,
        new_server_serial: Option<&str>,
        prepared_credential: Option<&PreparedNodeAgentCredential>,
        audit: Option<&AuditOutboxInsert>,
        migration_tls: Option<&IssuedMigrationTlsMetadata>,
    ) -> Result<NodeCredentialRotationOutcome, StoreError> {
        if let Some(metadata) = migration_tls {
            validate_migration_tls_metadata_for_node(node_id, metadata)?;
        }
        let mut tx = self.pool.begin().await?;
        if !Self::rotate_certificate_serials_on(
            &mut tx,
            node_id,
            expected_client_serial,
            presented_client_serial,
            new_client_serial,
            new_server_serial,
        )
        .await?
        {
            tx.rollback().await?;
            return Ok(NodeCredentialRotationOutcome {
                rotated: false,
                node_credential: None,
            });
        }
        // The issued-serial history and credential commit with the serial
        // update: any failure rolls the rotation back instead of leaving an
        // unrecorded credential in the wild.
        record_issued_certificate_serial_on(&mut tx, node_id, Some(new_client_serial), "client")
            .await?;
        record_issued_certificate_serial_on(&mut tx, node_id, new_server_serial, "server").await?;
        if let Some(metadata) = migration_tls {
            record_issued_migration_tls_on(&mut tx, metadata).await?;
        }
        let node_credential = match prepared_credential {
            Some(prepared) => {
                if prepared.node_id != node_id.as_str() {
                    tx.rollback().await?;
                    return Err(StoreError::InvalidConfiguration {
                        reason: format!(
                            "prepared node agent credential is bound to node {}, not {node_id}",
                            prepared.node_id
                        ),
                    });
                }
                Some(
                    issue_or_rotate_node_agent_credential_on(&mut tx, prepared, Some("rotation"))
                        .await?,
                )
            }
            None => None,
        };
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(NodeCredentialRotationOutcome {
            rotated: true,
            node_credential,
        })
    }

    async fn rotate_certificate_serials_on(
        conn: &mut sqlx::SqliteConnection,
        node_id: &NodeId,
        expected_client_serial: &str,
        presented_client_serial: &str,
        new_client_serial: &str,
        new_server_serial: Option<&str>,
    ) -> Result<bool, StoreError> {
        let expires_in = format!("+{PREVIOUS_CERTIFICATE_PROOF_WINDOW_SECS} seconds");
        let result = sqlx::query(ROTATE_NODE_CERTIFICATE_SQL)
            .bind(node_id.as_str())
            .bind(expected_client_serial)
            .bind(new_client_serial)
            .bind(new_server_serial)
            .bind(presented_client_serial)
            .bind(expires_in)
            .execute(&mut *conn)
            .await?;

        Ok(result.rows_affected() == 1)
    }

    /// Overwrite a node's certificate serial (insecure/dev legacy rows only).
    ///
    /// `audit` follows [`Self::rotate_certificate_serials`]: when present the
    /// update and the outbox enqueue are one transaction, and a missing node
    /// row commits neither.
    pub async fn update_certificate_serial(
        &self,
        node_id: &NodeId,
        serial: &str,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        self.update_certificate_serial_with_credential(node_id, serial, None, audit)
            .await
            .map(|_| ())
    }

    /// Insecure/dev legacy-row update with optional atomic credential issuance.
    pub async fn update_certificate_serial_with_credential(
        &self,
        node_id: &NodeId,
        serial: &str,
        prepared_credential: Option<&PreparedNodeAgentCredential>,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<Option<IssuedNodeAgentCredential>, StoreError> {
        self.update_certificate_serial_with_credential_and_migration(
            node_id,
            serial,
            prepared_credential,
            audit,
            None,
        )
        .await
    }

    /// Insecure/dev legacy-row update with optional atomic credential and
    /// migration serial issuance. A missing node or invalid migration serial
    /// pair rolls back every write.
    pub async fn update_certificate_serial_with_credential_and_migration(
        &self,
        node_id: &NodeId,
        serial: &str,
        prepared_credential: Option<&PreparedNodeAgentCredential>,
        audit: Option<&AuditOutboxInsert>,
        migration_tls: Option<&IssuedMigrationTlsMetadata>,
    ) -> Result<Option<IssuedNodeAgentCredential>, StoreError> {
        if let Some(metadata) = migration_tls {
            validate_migration_tls_metadata_for_node(node_id, metadata)?;
        }
        let mut tx = self.pool.begin().await?;
        Self::update_certificate_serial_on(&mut tx, node_id, serial).await?;
        record_issued_certificate_serial_on(&mut tx, node_id, Some(serial), "client").await?;
        if let Some(metadata) = migration_tls {
            record_issued_migration_tls_on(&mut tx, metadata).await?;
        }
        let node_credential = match prepared_credential {
            Some(prepared) => {
                if prepared.node_id != node_id.as_str() {
                    tx.rollback().await?;
                    return Err(StoreError::InvalidConfiguration {
                        reason: format!(
                            "prepared node agent credential is bound to node {}, not {node_id}",
                            prepared.node_id
                        ),
                    });
                }
                Some(
                    issue_or_rotate_node_agent_credential_on(&mut tx, prepared, Some("rotation"))
                        .await?,
                )
            }
            None => None,
        };
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(node_credential)
    }

    async fn update_certificate_serial_on(
        conn: &mut sqlx::SqliteConnection,
        node_id: &NodeId,
        serial: &str,
    ) -> Result<(), StoreError> {
        let result = sqlx::query(UPDATE_NODE_CERTIFICATE_SQL)
            .bind(node_id.as_str())
            .bind(serial)
            .execute(&mut *conn)
            .await?;

        if result.rows_affected() == 0 {
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            });
        }

        Ok(())
    }

    /// Persist a bootstrap result report.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the upsert and the outbox enqueue share one transaction, so
    /// the evidence commits with the mutation or not at all.
    pub async fn upsert_bootstrap_result(
        &self,
        input: &NodeBootstrapResultInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                Self::upsert_bootstrap_result_on(&mut conn, input).await
            }
            Some(audit) => {
                let mut tx = self.pool.begin().await?;
                Self::upsert_bootstrap_result_on(&mut tx, input).await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    async fn upsert_bootstrap_result_on(
        conn: &mut sqlx::SqliteConnection,
        input: &NodeBootstrapResultInput,
    ) -> Result<(), StoreError> {
        sqlx::query(UPSERT_BOOTSTRAP_RESULT_SQL)
            .bind(input.node_id.as_str())
            .bind(&input.operation_id)
            .bind(input.success)
            .bind(&input.error_message)
            .bind(&input.details)
            .bind(input.started_unix_ms)
            .bind(input.completed_unix_ms)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Read the removal/membership base plus the current D-CL3 liveness
    /// projection for one node.
    ///
    /// Unlike the operator-facing list readers this deliberately returns
    /// tombstoned rows: removal safety itself needs to see `removed_at` and
    /// the last observed heartbeat/inventory to decide whether a node is
    /// reachable. A missing row is [`StoreError::NotFound`].
    pub async fn get_node_lifecycle(
        &self,
        node_id: &NodeId,
    ) -> Result<NodeLifecycleRow, StoreError> {
        sqlx::query_as::<_, NodeLifecycleRow>(NODE_LIFECYCLE_SQL)
            .bind(node_id.as_str())
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            })
    }

    /// List the workloads (live VMs) currently associated with a node, by
    /// desired placement (`vm_desired_state.target_node_id`) falling back to
    /// the last observed node (`vms.node_id`).
    ///
    /// Tombstoned VMs are excluded by the `live_vms` view. Used by removal
    /// safety and drain reporting.
    pub async fn list_node_workloads(
        &self,
        node_id: &NodeId,
    ) -> Result<Vec<NodeWorkloadRow>, StoreError> {
        let rows = sqlx::query_as::<_, NodeWorkloadRow>(NODE_WORKLOADS_SQL)
            .bind(node_id.as_str())
            .bind(node_id.as_str())
            .bind(node_id.as_str())
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Durably tombstone a node.
    ///
    /// One `BEGIN IMMEDIATE` transaction performs the whole removal record:
    /// stamp `removed_at`/`removed_by`/`removed_reason`, clear the console
    /// endpoint, set membership to `removed`, revoke **every** recorded
    /// certificate serial (current and predecessor client/server plus the
    /// complete issuance history), pause node scheduling, fail every
    /// **queued** operation owned by the node or one of its VMs with
    /// `NODE_REMOVED`, and mark the removal operation itself `Succeeded`.
    ///
    /// A `Running` operation may already be on the wire to the agent. The
    /// transaction therefore refuses to tombstone while any non-stop
    /// operation is `Running` and returns the operation ids in
    /// [`NodeRemovalOutcome::in_flight_operations`]; the caller must treat
    /// that as `NODE_REMOVAL_UNSAFE`. Because operation admission and
    /// claiming are guarded by `removed_at` in their own writes, no new
    /// operation can enter after this `BEGIN IMMEDIATE` transaction commits.
    ///
    /// `removed_at IS NOT NULL` is the tombstone predicate; `upsert_node` and
    /// `ensure_node_record` refuse an existing tombstone, so a removed id is
    /// never resurrected. Removal is idempotent: a second call returns
    /// `already_removed = true` with the original removal operation id,
    /// without touching the authoritative revocation row or the operation
    /// history.
    ///
    /// Volume-lease fencing is E07's contract and is intentionally a no-op
    /// here (there is no `volume_leases` table yet).
    pub async fn tombstone_node(
        &self,
        input: &NodeRemovalInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<NodeRemovalOutcome, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        let row = sqlx::query(SELECT_NODE_TOMBSTONE_SQL)
            .bind(input.node_id.as_str())
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: input.node_id.to_string(),
            });
        };

        let existing_removed_at: Option<String> = sqlx::Row::get(&row, "removed_at");
        if let Some(removed_at) = existing_removed_at {
            let removal_operation_id: Option<String> =
                sqlx::query_scalar(LATEST_REMOVAL_OPERATION_SQL)
                    .bind(input.node_id.as_str())
                    .fetch_optional(&mut *tx)
                    .await?;
            tx.rollback().await?;
            return Ok(NodeRemovalOutcome {
                removed_at,
                already_removed: true,
                revoked_serial: None,
                removal_operation_id,
                in_flight_operations: Vec::new(),
            });
        }
        let certificate_serial: Option<String> = sqlx::Row::get(&row, "certificate_serial");

        // A non-stop `Running` operation may already be on the wire. Refuse
        // before writing the tombstone; the caller reports
        // `NODE_REMOVAL_UNSAFE`.
        let running: Vec<String> = sqlx::query_scalar(RUNNING_NODE_OPERATIONS_ON_REMOVAL_SQL)
            .bind(&input.operation_id)
            .bind(input.node_id.as_str())
            .fetch_all(&mut *tx)
            .await?;
        if !running.is_empty() {
            tx.rollback().await?;
            return Ok(NodeRemovalOutcome {
                removed_at: String::new(),
                already_removed: false,
                revoked_serial: None,
                removal_operation_id: Some(input.operation_id.clone()),
                in_flight_operations: running,
            });
        }

        // Core-managed teardown is proven by terminal StopVm outcomes, not
        // by observed guest state. Stop intents are excluded from the legacy
        // Running guard above, so check them explicitly for Core authority
        // while the tombstone transaction holds the write lock. This also
        // closes the service poll/tombstone race.
        let active_core_stops: Vec<String> =
            sqlx::query_scalar(ACTIVE_CORE_MANAGED_STOP_OPERATIONS_ON_REMOVAL_SQL)
                .bind(&input.operation_id)
                .bind(input.node_id.as_str())
                .fetch_all(&mut *tx)
                .await?;
        if !active_core_stops.is_empty() {
            tx.rollback().await?;
            return Ok(NodeRemovalOutcome {
                removed_at: String::new(),
                already_removed: false,
                revoked_serial: None,
                removal_operation_id: Some(input.operation_id.clone()),
                in_flight_operations: active_core_stops,
            });
        }

        // A terminal StartVm is not an active-operation barrier: the CP may
        // already have recorded the submit ack while the Core executor has
        // not yet created the VMM. Recheck start/power intent against the
        // last successful StopVm inside this same write transaction so such
        // an intent cannot slip between the service's final proof poll and
        // the tombstone. The stop must also carry a strictly newer
        // generation; Core accepts equal generations, so an equal-generation
        // delayed StartVm remains unfenced.
        let unfenced_start_power: Vec<String> =
            sqlx::query_scalar(UNFENCED_CORE_MANAGED_START_POWER_ON_REMOVAL_SQL)
                .bind(&input.operation_id)
                .bind(input.node_id.as_str())
                .fetch_all(&mut *tx)
                .await?;
        if !unfenced_start_power.is_empty() {
            tx.rollback().await?;
            return Ok(NodeRemovalOutcome {
                removed_at: String::new(),
                already_removed: false,
                revoked_serial: None,
                removal_operation_id: Some(input.operation_id.clone()),
                in_flight_operations: unfenced_start_power,
            });
        }

        // Every other non-terminal operation is now known to be queued (or a
        // stop intent). Terminalize it in the same transaction as the
        // tombstone so nothing can be claimed afterwards.
        //
        // Capture the queued Attach/Detach intents first: each carries its
        // optimistic desired generation and the `vm=`/`prev=` correlation
        // naming the attachment to restore. Both are reverted in this same
        // transaction so a removed node's queued attach/detach never strands
        // the volume's desired topology (review major 4).
        let volume_topology_ops: Vec<FailedVolumeTopologyOpRow> =
            sqlx::query_as(FAILED_VOLUME_TOPOLOGY_OPS_ON_REMOVAL_SQL)
                .bind(&input.operation_id)
                .bind(input.node_id.as_str())
                .fetch_all(&mut *tx)
                .await?;
        // Resolve each revert BEFORE the mass terminal write below. Both
        // detach targets and attach prev= values are optimistic; they may
        // only restore an attachment that was actually established. The
        // evidence is the pre-removal status of the volume's attachment
        // operations, which the mass write is about to overwrite (#1081).
        let mut volume_topology_reverts: Vec<(String, i64, Option<String>, String)> = Vec::new();
        for (operation_id, operation_type, volume_id, desired_generation, correlation_id) in
            &volume_topology_ops
        {
            let Some(desired_generation) = *desired_generation else {
                continue;
            };
            let Some(revert_target) = crate::operations::volume_topology_revert_target(
                operation_type,
                correlation_id.as_deref(),
            ) else {
                continue;
            };
            let Some(attached_vm_id) = crate::operations::volume_topology_revert_attachment_in(
                &mut tx,
                operation_type,
                volume_id,
                revert_target,
                operation_id,
                desired_generation,
            )
            .await?
            else {
                continue;
            };
            volume_topology_reverts.push((
                volume_id.clone(),
                desired_generation,
                attached_vm_id,
                operation_id.clone(),
            ));
        }
        // Snapshot-family markers are per-operation intents. Capture the
        // rows removal is about to fail, then clear each operation's own
        // marker (literal + owning operation id + name) in this same
        // transaction. A pre-0095 marker with a NULL owner is retained.
        let volume_snapshot_ops: Vec<(String, String, String, Option<String>)> =
            sqlx::query_as(FAILED_VOLUME_SNAPSHOT_OPS_ON_REMOVAL_SQL)
                .bind(&input.operation_id)
                .bind(input.node_id.as_str())
                .fetch_all(&mut *tx)
                .await?;
        // Capture the queued network attachment intents and resolve their
        // failure-only `vm_nic_desired_state` reverts before the mass terminal
        // write below. The revert is applied in this same transaction so a
        // removed node's queued attach/detach/replace never strands the
        // optimistic NIC row (review major 1).
        let network_attachment_ops: Vec<(String, Option<String>)> =
            sqlx::query_as(FAILED_NETWORK_ATTACHMENT_OPS_ON_REMOVAL_SQL)
                .bind(&input.operation_id)
                .bind(input.node_id.as_str())
                .fetch_all(&mut *tx)
                .await?;
        // Fail closed: every captured network operation must carry a complete,
        // parseable revert envelope in its correlation JSON. A malformed or
        // missing envelope aborts node removal (typed InvalidConfiguration)
        // instead of silently skipping the revert and stranding optimistic
        // state under a removed node.
        let mut network_attachment_reverts = Vec::with_capacity(network_attachment_ops.len());
        for (operation_id, correlation_id) in &network_attachment_ops {
            let revert = crate::operations::network_attachment_revert_from_correlation(
                correlation_id.as_deref(),
            )
            .map_err(|error| StoreError::InvalidConfiguration {
                reason: format!(
                    "network attachment operation {operation_id} has invalid \
                         correlation revert JSON: {error}"
                ),
            })?;
            network_attachment_reverts.push(revert);
        }
        // #1213: capture queued media/boot-order intents and resolve their
        // failure-only desired-state reverts before the mass terminal write.
        let media_boot_ops: Vec<(String, Option<String>)> =
            sqlx::query_as(FAILED_MEDIA_BOOT_OPS_ON_REMOVAL_SQL)
                .bind(&input.operation_id)
                .bind(input.node_id.as_str())
                .fetch_all(&mut *tx)
                .await?;
        let mut media_boot_reverts = Vec::with_capacity(media_boot_ops.len());
        for (operation_id, correlation_id) in &media_boot_ops {
            let revert = crate::operations::media_boot_revert_from_correlation(
                correlation_id.as_deref(),
            )
            .map_err(|error| StoreError::InvalidConfiguration {
                reason: format!(
                    "media/boot-order operation {operation_id} has invalid correlation revert JSON: {error}"
                ),
            })?;
            media_boot_reverts.push(revert);
        }
        let error_message = format!("node {} was removed", input.node_id);
        sqlx::query(FAIL_NODE_OPERATIONS_ON_REMOVAL_SQL)
            .bind(&input.operation_id)
            .bind(input.node_id.as_str())
            .bind(&error_message)
            .bind(input.removed_unix_ms)
            .execute(&mut *tx)
            .await?;
        for (operation_id, operation_type, volume_id, correlation_id) in volume_snapshot_ops {
            let Some(marker) = crate::operations::snapshot_op_for_operation_type(&operation_type)
            else {
                continue;
            };
            let Some(snapshot_name) =
                crate::operations::snapshot_name_from_correlation(correlation_id.as_deref())
            else {
                // Fail closed: without the operation's snapshot name the
                // clear cannot prove it owns the marker (a legacy or
                // replayed row may carry a different name), so it is
                // retained.
                continue;
            };
            sqlx::query(crate::operations::CLEAR_VOLUME_SNAPSHOT_INTENT_SQL)
                .bind(&volume_id)
                .bind(marker)
                .bind(&operation_id)
                .bind(snapshot_name)
                .execute(&mut *tx)
                .await?;
        }
        for (volume_id, desired_generation, attached_vm_id, operation_id) in volume_topology_reverts
        {
            // #1081 review: use the failed operation's accept-time
            // attachment marker when present, so a sibling resize that
            // advanced the shared generation does not skip the revert. The
            // generation CAS remains only for legacy NULL markers.
            crate::operations::revert_volume_attachment_in(
                &mut tx,
                &volume_id,
                &operation_id,
                desired_generation,
                attached_vm_id.as_deref(),
            )
            .await?;
        }
        // Reverts are captured newest-first and folded per NIC so overlapping
        // queued mutations undo chronologically to the original state. Any
        // collision/failure propagates and rolls back the removal transaction
        // rather than terminalising the operation with a stranded NIC row.
        crate::operations::revert_network_attachments_in(&mut tx, &network_attachment_reverts)
            .await?;
        for revert in &media_boot_reverts {
            let _ = crate::operations::revert_media_boot_in(&mut tx, revert).await?;
        }

        sqlx::query(TOMBSTONE_NODE_SQL)
            .bind(input.node_id.as_str())
            .bind(&input.removed_by)
            .bind(&input.reason)
            .bind(input.removed_unix_ms)
            .execute(&mut *tx)
            .await?;

        // Removal withdraws storage facts: a removed node offers no classes.
        // Node removal tombstones (`UPDATE nodes SET removed_at = ...`) and
        // never hard-deletes the row, so the `node_nfs_mounts` FK
        // ON DELETE CASCADE does not fire. Delete explicitly in the same
        // transaction so facts can never outlive removal.
        sqlx::query("DELETE FROM node_nfs_mounts WHERE node_id = ?")
            .bind(input.node_id.as_str())
            .execute(&mut *tx)
            .await?;

        // Removal also withdraws hugepage inventory facts in the same
        // transaction so stale pools can never be trusted after removal.
        sqlx::query("DELETE FROM node_hugepage_pools WHERE node_id = ?")
            .bind(input.node_id.as_str())
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM node_hugepage_inventory WHERE node_id = ?")
            .bind(input.node_id.as_str())
            .execute(&mut *tx)
            .await?;

        // #1256 slice 3b: removal withdraws host CPU topology facts in the
        // same transaction for the same soft-tombstone reason. Delete the
        // topology rows explicitly before the inventory row so no stale
        // possible-CPU facts outlive node removal.
        sqlx::query("DELETE FROM node_cpu_topology WHERE node_id = ?")
            .bind(input.node_id.as_str())
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM node_cpu_inventory WHERE node_id = ?")
            .bind(input.node_id.as_str())
            .execute(&mut *tx)
            .await?;

        // Same for the migration-network endpoint: a removed node must never
        // keep an eligible-looking advertise address that a shared migration
        // preflight could trust.
        sqlx::query("DELETE FROM node_migration_endpoints WHERE node_id = ?")
            .bind(input.node_id.as_str())
            .execute(&mut *tx)
            .await?;

        let removed_at: String = sqlx::query_scalar(
            "SELECT removed_at FROM nodes WHERE node_id = ? AND removed_at IS NOT NULL",
        )
        .bind(input.node_id.as_str())
        .fetch_one(&mut *tx)
        .await?;

        // Removal contains the whole credential lineage atomically with the
        // tombstone: the current and predecessor client/server serials plus
        // every serial recorded in the issuance history. Revoking only
        // `nodes.certificate_serial` would leave a rotated predecessor (or any
        // older unexpired leaf) able to authenticate and rotate for a node
        // that no longer exists.
        let recorded: Option<RemovalSerials> = sqlx::query_as(SELECT_NODE_REMOVAL_SERIALS_SQL)
            .bind(input.node_id.as_str())
            .fetch_optional(&mut *tx)
            .await?;
        let history: Vec<String> = sqlx::query_scalar(SELECT_NODE_REMOVAL_ISSUED_SERIALS_SQL)
            .bind(input.node_id.as_str())
            .fetch_all(&mut *tx)
            .await?;
        let mut seen = HashSet::new();
        let mut serials = Vec::new();
        let recorded_serials = recorded
            .map(|(client, server, previous_client, previous_server)| {
                [client, server, previous_client, previous_server]
            })
            .unwrap_or_default();
        for serial in recorded_serials.into_iter().flatten().chain(history) {
            let serial = serial.trim();
            if serial.is_empty() || !seen.insert(serial.to_string()) {
                continue;
            }
            serials.push(serial.to_string());
        }

        let reason = format!("node removed: {}", input.reason);
        for serial in &serials {
            sqlx::query(INSERT_REMOVAL_REVOCATION_SQL)
                .bind(serial)
                .bind(input.node_id.as_str())
                .bind(&reason)
                .bind(input.removed_unix_ms)
                .bind(&input.removed_by)
                .execute(&mut *tx)
                .await?;
        }
        // Preserve the existing outcome contract: this is the active client
        // serial the removal denied (or `None` when the row never recorded
        // one), not merely the first serial in the lineage.
        let revoked_serial = certificate_serial;

        // #1054: containment includes the per-node agent credential lineage.
        // Only this node's active credential rows are revoked; other nodes are
        // unaffected.
        revoke_node_agent_credentials_on(
            &mut tx,
            input.node_id.as_str(),
            &reason,
            input.removed_by.as_deref(),
            None,
        )
        .await?;

        sqlx::query(PAUSE_NODE_SCHEDULING_ON_REMOVAL_SQL)
            .bind(input.node_id.as_str())
            .bind(input.removed_unix_ms)
            .execute(&mut *tx)
            .await?;

        sqlx::query(MARK_REMOVAL_OPERATION_SUCCEEDED_SQL)
            .bind(&input.operation_id)
            .bind(input.removed_unix_ms)
            .execute(&mut *tx)
            .await?;

        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }

        tx.commit().await?;

        Ok(NodeRemovalOutcome {
            removed_at,
            already_removed: false,
            revoked_serial,
            removal_operation_id: Some(input.operation_id.clone()),
            in_flight_operations: Vec::new(),
        })
    }

    /// Persist the durable membership base (`enrolled | active | cordoned |
    /// maintenance | removed`). Refuses to touch a tombstone.
    pub async fn set_membership_state(
        &self,
        node_id: &NodeId,
        membership_state: &str,
        updated_unix_ms: i64,
    ) -> Result<(), StoreError> {
        let result = sqlx::query(UPDATE_NODE_MEMBERSHIP_SQL)
            .bind(node_id.as_str())
            .bind(membership_state)
            .bind(updated_unix_ms)
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            });
        }
        Ok(())
    }
}

/// Result of an atomic certificate + node-credential rotation (#1054).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeCredentialRotationOutcome {
    /// `false` when the compare-and-swap lost; nothing was written.
    pub rotated: bool,
    /// The newly issued per-node credential when one was prepared.
    pub node_credential: Option<IssuedNodeAgentCredential>,
}

/// Both certificate serials recorded for a node (ADR-029 §3).
///
/// `certificate_serial` is the node-client identity; `server_certificate_serial`
/// is the node-server identity and is `None` until E01.3a-2 issues it.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct NodeCertificateSerials {
    pub node_id: String,
    pub certificate_serial: Option<String>,
    pub server_certificate_serial: Option<String>,
    /// The immediately previous node-client serial, if a rotation recorded
    /// one. Bounded to one predecessor; `NULL` after enrollment or when no
    /// rotation has completed.
    pub previous_certificate_serial: Option<String>,
    /// The immediately previous node-server serial, if a rotation issued a
    /// replacement server pair.
    pub previous_server_certificate_serial: Option<String>,
    /// End of the window in which `previous_certificate_serial` may prove
    /// possession. `NULL` means no predecessor or an already-expired one;
    /// rotation refuses a predecessor proof in both cases.
    pub previous_certificate_proof_expires_at: Option<time::OffsetDateTime>,
}

/// One certificate serial the control plane issued to a node.
///
/// `kind` is `client` (node-client identity, agent → CP) or `server`
/// (node-server identity, CP → agent). The table is append-only so containment
/// still sees serials that a later rotation or re-enrollment displaced from
/// `nodes.certificate_serial` / `previous_certificate_serial`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct IssuedNodeCertificateSerial {
    pub node_id: String,
    pub serial: String,
    pub kind: String,
    pub issued_at: String,
}

/// A live node row's current denylist state (ADR-029 §3).
///
/// `identity_revoked` is true when either current serial — node-client
/// (`certificate_serial`) or node-server (`server_certificate_serial`) — has a
/// row in `node_certificate_revocations`. The serials are carried for
/// operator diagnostics; dispatch errors deliberately do not echo them.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct NodeIdentityRevocationState {
    pub node_id: String,
    pub certificate_serial: Option<String>,
    pub server_certificate_serial: Option<String>,
    pub identity_revoked: bool,
}

#[derive(Clone)]
pub struct NodeUpsertInput {
    pub node_id: NodeId,
    pub hostname: String,
    pub display_name: String,
    pub certificate_serial: Option<String>,
    /// The node-server certificate serial (ADR-029 §3). `None` means this
    /// caller does not carry a server identity; the upsert preserves any
    /// already-recorded value rather than wiping it.
    pub server_certificate_serial: Option<String>,
    pub agent_version: Option<String>,
    pub control_plane_version: Option<String>,
    /// Learned agent endpoint advertisement (ADR-029 §4). `None` means the
    /// report carries no advertisement: an existing endpoint is preserved and
    /// a newly inserted row keeps the Unix default.
    pub agent_transport: Option<NodeTransport>,
    pub agent_grpc_address: Option<String>,
    pub agent_grpc_port: Option<u16>,
    pub agent_advertise_addr: Option<String>,
    pub enrolled_unix_ms: i64,
    pub last_seen_unix_ms: i64,
}

#[derive(Clone)]
pub struct NodeInventoryInput {
    pub node_id: NodeId,
    pub architecture: String,
    pub kernel_version: Option<String>,
    pub os_release: Option<String>,
    pub cpu_count: i32,
    pub memory_bytes: i64,
    pub disk_bytes: Option<i64>,
    pub cloud_hypervisor_version: Option<String>,
    pub chv_agent_version: Option<String>,
    pub chv_stord_version: Option<String>,
    pub chv_nwd_version: Option<String>,
    pub host_bundle_version: Option<String>,
    pub inventory_status: Option<String>,
    pub storage_classes: Option<serde_json::Value>,
    pub network_capabilities: Option<serde_json::Value>,
    pub labels: Option<serde_json::Value>,
    pub hypervisor_capabilities: Option<serde_json::Value>,
    /// #378: the node's authority mode, using the agent config's
    /// kebab-case spellings ([`AUTHORITY_MODE_LEGACY`] and friends).
    /// `None` = not reported (fail-open).
    pub authority_mode: Option<String>,
    /// #959: the agent advertised `NodeInventory.legacy_copy_replay_v1`.
    /// `false` for a pre-#959 agent, a node with no inventory row, and any
    /// report whose field is absent — the replay marker must stay off unless
    /// the node affirmatively claims the fence.
    pub legacy_copy_replay_v1: bool,
    /// Learned agent endpoint advertisement (ADR-029 §4). `None` leaves the
    /// persisted endpoint and generation unchanged.
    pub agent_transport: Option<NodeTransport>,
    pub agent_grpc_address: Option<String>,
    pub agent_grpc_port: Option<u16>,
    pub agent_advertise_addr: Option<String>,
    pub reported_unix_ms: i64,
}

#[derive(Clone)]
pub struct NodeVersionInput {
    pub node_id: NodeId,
    pub component_name: String,
    pub version: String,
    pub source: Option<String>,
    pub reported_unix_ms: i64,
}

#[derive(Clone)]
pub struct NodeStatePatchInput {
    pub node_id: NodeId,
    pub desired_state: NodeState,
    pub desired_generation: Generation,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub state_reason: Option<String>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct NodeSchedulingPatchInput {
    pub node_id: NodeId,
    pub desired_generation: Generation,
    pub scheduling_paused: bool,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct NodeDrainIntentInput {
    pub node_id: NodeId,
    pub desired_generation: Generation,
    pub allow_workload_stop: Option<bool>,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct NodeBootstrapResultInput {
    pub node_id: NodeId,
    pub operation_id: Option<String>,
    pub success: bool,
    pub error_message: Option<String>,
    pub details: Option<serde_json::Value>,
    pub started_unix_ms: Option<i64>,
    pub completed_unix_ms: i64,
}

/// Removal/membership base plus the current liveness projection for a node.
#[derive(sqlx::FromRow, Debug, Clone, PartialEq, Eq)]
pub struct NodeLifecycleRow {
    pub node_id: String,
    pub removed_at: Option<String>,
    pub membership_state: String,
    pub desired_state: String,
    pub observed_state: String,
    pub health_status: Option<String>,
    pub heartbeat_age_seconds: Option<i64>,
    pub has_observation: bool,
    pub inventory_age_seconds: Option<i64>,
    pub has_inventory: bool,
    pub scheduling_paused: bool,
}

impl NodeLifecycleRow {
    pub fn is_removed(&self) -> bool {
        self.removed_at.is_some()
    }
}

/// Persisted endpoint advertisement for a live node (ADR-029 §4).
#[derive(sqlx::FromRow, Debug, Clone, PartialEq, Eq)]
pub struct NodeTransportRecord {
    pub node_id: String,
    pub agent_transport: String,
    pub agent_grpc_address: Option<String>,
    pub agent_grpc_port: Option<i64>,
    pub agent_advertise_addr: Option<String>,
    pub agent_endpoint_generation: i64,
}

impl NodeTransportRecord {
    /// The persisted transport. An unknown value fails closed: silently
    /// relabelling a remote node as local is the wrong-node dispatch hazard
    /// ADR-029 §5 forbids. A `tcp` row stays `tcp` even when its endpoint is
    /// incomplete — callers must consult [`Self::tcp_endpoint`] and refuse to
    /// dispatch rather than fall back to a Unix path.
    pub fn resolved_transport(&self) -> Result<NodeTransport, StoreError> {
        self.agent_transport.parse::<NodeTransport>().map_err(|_| {
            StoreError::InvalidConfiguration {
                reason: format!(
                    "node {} has unknown agent_transport {:?}",
                    self.node_id, self.agent_transport
                ),
            }
        })
    }

    /// The complete TCP dial pair, or `None` when the persisted advertisement
    /// is partial or malformed. A `tcp` row with `None` is a misconfigured
    /// node, never a Unix endpoint.
    pub fn tcp_endpoint(&self) -> Option<(&str, u16)> {
        let address = self.agent_grpc_address.as_deref()?.trim();
        if address.is_empty() {
            return None;
        }
        let port = self.agent_grpc_port?;
        if !(1..=i64::from(u16::MAX)).contains(&port) {
            return None;
        }
        Some((address, u16::try_from(port).ok()?))
    }
}

/// One VM associated with a node, for removal safety and drain reporting.
#[derive(sqlx::FromRow, Debug, Clone, PartialEq, Eq)]
pub struct NodeWorkloadRow {
    pub vm_id: String,
    pub node_id: String,
    pub desired_power_state: Option<String>,
    pub runtime_status: Option<String>,
    pub has_observation: bool,
}

/// Input for [`NodeRepository::tombstone_node`].
#[derive(Debug, Clone)]
pub struct NodeRemovalInput {
    pub node_id: NodeId,
    /// The removal operation this transaction must terminate as `Succeeded`.
    pub operation_id: String,
    pub reason: String,
    pub removed_by: Option<String>,
    pub removed_unix_ms: i64,
}

/// Result of [`NodeRepository::tombstone_node`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRemovalOutcome {
    pub removed_at: String,
    /// `true` when the node was already tombstoned; the second call is a
    /// no-op and `revoked_serial` is `None`.
    pub already_removed: bool,
    /// The certificate serial revoked by this call, if the node had one.
    pub revoked_serial: Option<String>,
    /// The recorded removal operation: the caller's own operation on a fresh
    /// removal, or the original operation on an idempotent replay.
    pub removal_operation_id: Option<String>,
    /// Non-stop operations that were still `Running`. Non-empty means the
    /// tombstone was **not** written and the caller must refuse with
    /// `NODE_REMOVAL_UNSAFE`.
    pub in_flight_operations: Vec<String>,
}

fn generation_to_i64(generation: Generation) -> Result<i64, StoreError> {
    i64::try_from(generation.get()).map_err(|source| StoreError::InvalidConfiguration {
        reason: format!("generation out of range for bigint column: {source}"),
    })
}

/// Normalized endpoint columns for one upsert/inventory write.
///
/// `reported == false` means the caller sent no advertisement; the persisted
/// endpoint is left untouched. A Unix advertisement clears the TCP columns, and
/// a TCP advertisement requires a host and a non-zero port.
struct EndpointBinding<'a> {
    transport: Option<&'a str>,
    address: Option<&'a str>,
    port: Option<i64>,
    advertise_addr: Option<&'a str>,
    reported: bool,
}

impl<'a> EndpointBinding<'a> {
    fn from_upsert(input: &'a NodeUpsertInput) -> Result<Self, StoreError> {
        Self::new(
            input.node_id.as_str(),
            input.agent_transport,
            input.agent_grpc_address.as_deref(),
            input.agent_grpc_port,
            input.agent_advertise_addr.as_deref(),
        )
    }

    fn from_inventory(input: &'a NodeInventoryInput) -> Result<Self, StoreError> {
        Self::new(
            input.node_id.as_str(),
            input.agent_transport,
            input.agent_grpc_address.as_deref(),
            input.agent_grpc_port,
            input.agent_advertise_addr.as_deref(),
        )
    }

    fn new(
        node_id: &str,
        transport: Option<NodeTransport>,
        address: Option<&'a str>,
        port: Option<u16>,
        advertise_addr: Option<&'a str>,
    ) -> Result<Self, StoreError> {
        let Some(transport) = transport else {
            return Ok(Self {
                transport: None,
                address: None,
                port: None,
                advertise_addr: None,
                reported: false,
            });
        };

        match transport {
            NodeTransport::Unix => Ok(Self {
                transport: Some(NodeTransport::Unix.as_str()),
                address: None,
                port: None,
                advertise_addr: None,
                reported: true,
            }),
            NodeTransport::Tcp => {
                let address = address
                    .map(str::trim)
                    .filter(|address| !address.is_empty())
                    .ok_or_else(|| StoreError::InvalidConfiguration {
                        reason: format!(
                            "node {node_id}: tcp agent endpoint requires agent_grpc_address"
                        ),
                    })?;
                let port = port.filter(|port| *port != 0).ok_or_else(|| {
                    StoreError::InvalidConfiguration {
                        reason: format!(
                            "node {node_id}: tcp agent endpoint requires a non-zero agent_grpc_port"
                        ),
                    }
                })?;
                let advertise_addr = advertise_addr
                    .map(str::trim)
                    .filter(|address| !address.is_empty())
                    .unwrap_or(address);
                Ok(Self {
                    transport: Some(NodeTransport::Tcp.as_str()),
                    address: Some(address),
                    port: Some(i64::from(port)),
                    advertise_addr: Some(advertise_addr),
                    reported: true,
                })
            }
        }
    }
}
