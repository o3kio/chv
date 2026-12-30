use crate::attach_payload::{attach_dispatch_payload, resize_identity_correlation};
use crate::audit_outbox::{enqueue_adopted_row, AuditOutboxInsert};
use crate::snapshot_name_from_correlation;
use crate::{NetworkExposureInput, StoreError, StorePool};
use chv_controlplane_types::domain::{Generation, NodeId, OperationId, ResourceId};

const UPSERT_VM_SQL: &str = r#"
INSERT INTO vms (
    vm_id,
    node_id,
    display_name,
    tenant_id,
    placement_policy,
    updated_at
)
VALUES (
    $1,
    $2,
    $3,
    $4,
    $5,
    strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch')
)
ON CONFLICT (vm_id) DO UPDATE SET
    node_id = EXCLUDED.node_id,
    -- #1202: agent desired-state fragments carry the fragment VM id as
    -- `display_name` and do not carry operator metadata. Omitting the
    -- metadata columns here preserves operator display_name, description
    -- and labels across reconciliation; only the dedicated metadata
    -- projection updates them after the initial insert.
    tenant_id = EXCLUDED.tenant_id,
    placement_policy = EXCLUDED.placement_policy,
    updated_at = EXCLUDED.updated_at
"#;

const UPSERT_VM_DESIRED_STATE_SQL: &str = r#"
INSERT INTO vm_desired_state (
    vm_id,
    desired_generation,
    desired_status,
    requested_by,
    updated_by,
    target_node_id,
    cpu_count,
    memory_bytes,
    image_ref,
    boot_mode,
    desired_power_state,
    vsock_enabled,
    requested_at,
    updated_at,
    platform_uuid,
    boot_contract_version,
    boot_v1_mode,
    boot_ref_digest,
    boot_cmdline,
    boot_kernel_release,
    boot_ref_size_bytes,
    boot_ref_media_type,
    boot_ref_architecture,
    balloon_enabled,
    balloon_size_bytes,
    balloon_deflate_on_oom,
    balloon_free_page_reporting,
    boot_order_json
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
    COALESCE($12, 0),
    strftime('%Y-%m-%dT%H:%M:%SZ', $13 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $13 / 1000.0, 'unixepoch'),
    $14,
    $15,
    $16,
    $17,
    $18,
    $19,
    $20,
    $21,
    $22,
    $23,
    $24,
    $25,
    $26,
    $27
)
ON CONFLICT (vm_id) DO UPDATE SET
    desired_generation = EXCLUDED.desired_generation,
    desired_status = EXCLUDED.desired_status,
    requested_by = EXCLUDED.requested_by,
    updated_by = EXCLUDED.updated_by,
    target_node_id = EXCLUDED.target_node_id,
    cpu_count = EXCLUDED.cpu_count,
    memory_bytes = EXCLUDED.memory_bytes,
    image_ref = EXCLUDED.image_ref,
    boot_mode = EXCLUDED.boot_mode,
    desired_power_state = EXCLUDED.desired_power_state,
    vsock_enabled = COALESCE($12, vm_desired_state.vsock_enabled),
    requested_at = EXCLUDED.requested_at,
    updated_at = EXCLUDED.updated_at,
    -- #1250: identity is assigned once and never regenerated/client-overwritable.
    platform_uuid = COALESCE(vm_desired_state.platform_uuid, EXCLUDED.platform_uuid),
    -- #1253 / ADR-022: v1 boot identity is preserved when an unrelated
    -- fragment/update omits it; an explicit v1 write replaces the whole
    -- boot tuple atomically (including clearing fields that the new mode
    -- does not carry, e.g. cmdline on a firmware switch).
    boot_contract_version = CASE
        WHEN EXCLUDED.boot_contract_version IS NULL THEN vm_desired_state.boot_contract_version
        ELSE EXCLUDED.boot_contract_version
    END,
    boot_v1_mode = CASE
        WHEN EXCLUDED.boot_contract_version IS NULL THEN vm_desired_state.boot_v1_mode
        ELSE EXCLUDED.boot_v1_mode
    END,
    boot_ref_digest = CASE
        WHEN EXCLUDED.boot_contract_version IS NULL THEN vm_desired_state.boot_ref_digest
        ELSE EXCLUDED.boot_ref_digest
    END,
    boot_cmdline = CASE
        WHEN EXCLUDED.boot_contract_version IS NULL THEN vm_desired_state.boot_cmdline
        ELSE EXCLUDED.boot_cmdline
    END,
    boot_kernel_release = CASE
        WHEN EXCLUDED.boot_contract_version IS NULL THEN vm_desired_state.boot_kernel_release
        ELSE EXCLUDED.boot_kernel_release
    END,
    boot_ref_size_bytes = CASE
        WHEN EXCLUDED.boot_contract_version IS NULL THEN vm_desired_state.boot_ref_size_bytes
        ELSE EXCLUDED.boot_ref_size_bytes
    END,
    boot_ref_media_type = CASE
        WHEN EXCLUDED.boot_contract_version IS NULL THEN vm_desired_state.boot_ref_media_type
        ELSE EXCLUDED.boot_ref_media_type
    END,
    boot_ref_architecture = CASE
        WHEN EXCLUDED.boot_contract_version IS NULL THEN vm_desired_state.boot_ref_architecture
        ELSE EXCLUDED.boot_ref_architecture
    END,
    -- #1254: optional virtio-balloon desired state. An upsert that omits the
    -- balloon (`$23 IS NULL`) preserves the existing row; an explicit
    -- configuration writes the whole coherent tuple atomically. Presence and
    -- features are create-time immutable (enforced by the service/Core), so
    -- ordinary fragments can carry the tuple without clearing it.
    balloon_enabled = CASE
        WHEN $23 IS NULL THEN vm_desired_state.balloon_enabled
        ELSE EXCLUDED.balloon_enabled
    END,
    balloon_size_bytes = CASE
        WHEN $23 IS NULL THEN vm_desired_state.balloon_size_bytes
        ELSE EXCLUDED.balloon_size_bytes
    END,
    balloon_deflate_on_oom = CASE
        WHEN $23 IS NULL THEN vm_desired_state.balloon_deflate_on_oom
        ELSE EXCLUDED.balloon_deflate_on_oom
    END,
    balloon_free_page_reporting = CASE
        WHEN $23 IS NULL THEN vm_desired_state.balloon_free_page_reporting
        ELSE EXCLUDED.balloon_free_page_reporting
    END,
    -- #1213: optional firmware boot-order hint. Omitting it (`$27 IS NULL`)
    -- preserves the stored order; `Some(&[])` explicitly clears it.
    boot_order_json = CASE
        WHEN $27 IS NULL THEN vm_desired_state.boot_order_json
        ELSE EXCLUDED.boot_order_json
    END
WHERE vm_desired_state.desired_generation <= EXCLUDED.desired_generation
"#;

const ENSURE_VM_PLATFORM_UUID_SQL: &str = r#"
UPDATE vm_desired_state
SET platform_uuid = COALESCE(platform_uuid, $2)
WHERE vm_id = $1
RETURNING platform_uuid
"#;

const UPSERT_VOLUME_SQL: &str = r#"
INSERT INTO volumes (
    volume_id,
    node_id,
    display_name,
    capacity_bytes,
    volume_kind,
    storage_class,
    owner_id,
    image_type,
    migratable,
    export_ref,
    max_bytes_per_sec,
    max_iops,
    max_bytes_burst,
    max_iops_burst,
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
    COALESCE($9, 'raw'),
    COALESCE($10, 0),
    $11,
    $12,
    $13,
    $14,
    $15,
    strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch')
)
ON CONFLICT (volume_id) DO UPDATE SET
    node_id = EXCLUDED.node_id,
    display_name = EXCLUDED.display_name,
    capacity_bytes = EXCLUDED.capacity_bytes,
    volume_kind = EXCLUDED.volume_kind,
    storage_class = EXCLUDED.storage_class,
    -- Ownership is never cleared by a re-upsert: callers that do not know
    -- the owner (e.g. the agent volume-fragment reconcile) pass NULL and
    -- must not strip the owner a BFF creation or clone set (#381 review:
    -- an ownerless volume is admin-only in the BFF, so a NULL-overwrite
    -- would lock non-admin operators out of their own clones).
    owner_id = COALESCE(EXCLUDED.owner_id, volumes.owner_id),
    -- Image format and migratability are likewise never reset by an
    -- upsert that does not carry them. The INSERT coalesces NULL to the
    -- new-row defaults, so EXCLUDED is not NULL here; the bound
    -- parameter ($9/$10) is the only signal that the caller spoke.
    image_type = CASE
        WHEN $9 IS NULL THEN volumes.image_type
        ELSE EXCLUDED.image_type
    END,
    migratable = CASE
        WHEN $10 IS NULL THEN volumes.migratable
        ELSE EXCLUDED.migratable
    END,
    -- E07: portable-export linkage is likewise preserved when a writer
    -- does not carry it (agent fragment/metadata upserts). Only a caller
    -- that explicitly supplies export_ref changes it.
    export_ref = CASE
        WHEN $11 IS NULL THEN volumes.export_ref
        ELSE EXCLUDED.export_ref
    END,
    -- #1258: disk QoS is likewise preserved when an agent fragment does not
    -- carry it. The BFF's explicit update_qos action writes the columns
    -- directly (including clearing them) inside its own audited transaction.
    max_bytes_per_sec = CASE
        WHEN $12 IS NULL THEN volumes.max_bytes_per_sec
        ELSE EXCLUDED.max_bytes_per_sec
    END,
    max_iops = CASE
        WHEN $13 IS NULL THEN volumes.max_iops
        ELSE EXCLUDED.max_iops
    END,
    max_bytes_burst = CASE
        WHEN $14 IS NULL THEN volumes.max_bytes_burst
        ELSE EXCLUDED.max_bytes_burst
    END,
    max_iops_burst = CASE
        WHEN $15 IS NULL THEN volumes.max_iops_burst
        ELSE EXCLUDED.max_iops_burst
    END,
    updated_at = EXCLUDED.updated_at
"#;

/// Strict insert for the clone target's physical row (#384): unlike
/// `UPSERT_VOLUME_SQL`, there is no DO UPDATE — the clone target must NOT
/// exist, so a concurrent same-target materialization fails closed here
/// (rows_affected == 0) instead of last-writer-wins overwriting the
/// winner's shape.
const INSERT_VOLUME_FOR_CLONE_SQL: &str = r#"
INSERT INTO volumes (
    volume_id,
    node_id,
    display_name,
    capacity_bytes,
    volume_kind,
    storage_class,
    owner_id,
    image_type,
    migratable,
    export_ref,
    max_bytes_per_sec,
    max_iops,
    max_bytes_burst,
    max_iops_burst,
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
    $9,
    $10,
    $11,
    $12,
    $13,
    $14,
    $15,
    strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch')
)
ON CONFLICT (volume_id) DO NOTHING
"#;

const UPSERT_VOLUME_DESIRED_STATE_SQL: &str = r#"
INSERT INTO volume_desired_state (
    volume_id,
    desired_generation,
    desired_status,
    requested_by,
    updated_by,
    attached_vm_id,
    attachment_mode,
    device_name,
    read_only,
    resize_to_bytes,
    clone_source_volume_id,
    requested_at,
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
    strftime('%Y-%m-%dT%H:%M:%SZ', $12 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $12 / 1000.0, 'unixepoch')
)
ON CONFLICT (volume_id) DO UPDATE SET
    desired_generation = EXCLUDED.desired_generation,
    desired_status = EXCLUDED.desired_status,
    requested_by = EXCLUDED.requested_by,
    updated_by = EXCLUDED.updated_by,
    attached_vm_id = EXCLUDED.attached_vm_id,
    attachment_mode = EXCLUDED.attachment_mode,
    device_name = EXCLUDED.device_name,
    read_only = EXCLUDED.read_only,
    resize_to_bytes = EXCLUDED.resize_to_bytes,
    clone_source_volume_id = EXCLUDED.clone_source_volume_id,
    -- #1081: a metadata/fragment upsert must not steal or erase the
    -- operation-specific attachment evidence while it leaves the
    -- attachment itself unchanged (resize, snapshot, and agent fragment
    -- reconciles all preserve the pointer). A genuine pointer change makes
    -- the previous operation's evidence stale, so clear it.
    attachment_operation_id = CASE
        WHEN volume_desired_state.attached_vm_id IS EXCLUDED.attached_vm_id
        THEN volume_desired_state.attachment_operation_id
        ELSE NULL
    END,
    -- #1203: durable online attachment identity follows the same ownership
    -- rule as the attachment operation marker: metadata/fragment upserts
    -- preserve it only while the attachment pointer is unchanged; changing
    -- the pointer clears the stale identity atomically with the marker.
    attachment_id = CASE
        WHEN volume_desired_state.attached_vm_id IS EXCLUDED.attached_vm_id
        THEN volume_desired_state.attachment_id
        ELSE NULL
    END,
    -- Row 16: preserve the resize operation owner while the patch leaves the
    -- resize marker unchanged; clear it when the fragment changes the value.
    resize_operation_id = CASE
        WHEN volume_desired_state.resize_to_bytes IS EXCLUDED.resize_to_bytes
        THEN volume_desired_state.resize_operation_id
        ELSE NULL
    END,
    requested_at = EXCLUDED.requested_at,
    updated_at = EXCLUDED.updated_at
WHERE volume_desired_state.desired_generation <= EXCLUDED.desired_generation
"#;

// E03 (ADR-032): identity/L2 columns live on `networks`. A `NULL`
// `vlan_id` means untagged; the remaining fields carry COALESCE defaults so
// an older fragment writer (which omits them) preserves what a newer writer
// already recorded instead of silently resetting MTU/DHCP/role.
const UPSERT_NETWORK_SQL: &str = r#"
INSERT INTO networks (
    network_id,
    node_id,
    display_name,
    network_class,
    vlan_id,
    uplink_iface,
    l2_segment_id,
    mtu,
    dhcp_mode,
    migratable,
    untagged,
    role,
    updated_at
)
VALUES (
    $1,
    $2,
    $3,
    $4,
    $5,
    NULLIF(trim($6), ''),
    NULLIF(trim($7), ''),
    COALESCE($8, 1500),
    COALESCE($9, 'chv'),
    COALESCE($10, 0),
    COALESCE($11, 0),
    COALESCE($12, 'tenant'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $13 / 1000.0, 'unixepoch')
)
ON CONFLICT (network_id) DO UPDATE SET
    node_id = EXCLUDED.node_id,
    display_name = EXCLUDED.display_name,
    network_class = COALESCE(EXCLUDED.network_class, networks.network_class),
    vlan_id = COALESCE($5, networks.vlan_id),
    uplink_iface = COALESCE(NULLIF(trim($6), ''), networks.uplink_iface),
    l2_segment_id = COALESCE(NULLIF(trim($7), ''), networks.l2_segment_id),
    mtu = COALESCE($8, networks.mtu),
    dhcp_mode = COALESCE($9, networks.dhcp_mode),
    migratable = COALESCE($10, networks.migratable),
    untagged = COALESCE($11, networks.untagged),
    role = COALESCE($12, networks.role),
    updated_at = EXCLUDED.updated_at
"#;

const UPSERT_NETWORK_DESIRED_STATE_SQL: &str = r#"
INSERT INTO network_desired_state (
    network_id,
    desired_generation,
    desired_status,
    requested_by,
    updated_by,
    firewall_rules_json,
    nat_rules_json,
    dhcp_scope_json,
    dns_enabled,
    dns_scope_json,
    requested_at,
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
    strftime('%Y-%m-%dT%H:%M:%SZ', $11 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $11 / 1000.0, 'unixepoch')
)
ON CONFLICT (network_id) DO UPDATE SET
    desired_generation = EXCLUDED.desired_generation,
    desired_status = EXCLUDED.desired_status,
    requested_by = EXCLUDED.requested_by,
    updated_by = EXCLUDED.updated_by,
    firewall_rules_json = EXCLUDED.firewall_rules_json,
    nat_rules_json = EXCLUDED.nat_rules_json,
    dhcp_scope_json = EXCLUDED.dhcp_scope_json,
    dns_enabled = EXCLUDED.dns_enabled,
    dns_scope_json = EXCLUDED.dns_scope_json,
    requested_at = EXCLUDED.requested_at,
    updated_at = EXCLUDED.updated_at
WHERE network_desired_state.desired_generation <= EXCLUDED.desired_generation
  -- #499: never journal over a delete tombstone. Network delete keeps
  -- the NDS row with a terminal 'Deleting' status (the #522 volume
  -- tombstone pattern); this IS NOT term makes the conflict arm refuse
  -- a late agent fragment (or any other writer) that would otherwise
  -- re-materialize the row's intent and, through the tx-coupled
  -- physical upsert, resurrect the deleted network. The INSERT path
  -- (no row) is closed by construction: the tombstone IS the row.
  -- IS NOT is NULL-safe: a NULL-status row passes the guard.
  AND network_desired_state.desired_status IS NOT 'Deleting'
"#;

const PATCH_VM_POWER_STATE_SQL: &str = r#"
INSERT INTO vm_desired_state (
    vm_id,
    desired_generation,
    desired_status,
    requested_by,
    updated_by,
    target_node_id,
    desired_power_state,
    requested_at,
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
    strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch')
)
ON CONFLICT (vm_id) DO UPDATE SET
    desired_generation = EXCLUDED.desired_generation,
    desired_status = EXCLUDED.desired_status,
    requested_by = EXCLUDED.requested_by,
    updated_by = EXCLUDED.updated_by,
    target_node_id = COALESCE(EXCLUDED.target_node_id, vm_desired_state.target_node_id),
    desired_power_state = EXCLUDED.desired_power_state,
    requested_at = EXCLUDED.requested_at,
    updated_at = EXCLUDED.updated_at
WHERE vm_desired_state.desired_generation <= EXCLUDED.desired_generation
"#;

const PATCH_VM_RESOURCES_SQL: &str = r#"
UPDATE vm_desired_state SET
    cpu_count = COALESCE($2, cpu_count),
    memory_bytes = COALESCE($3, memory_bytes),
    desired_generation = $4,
    requested_by = $5,
    target_node_id = COALESCE($6, target_node_id),
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch')
WHERE vm_id = $1 AND desired_generation <= $4
  -- #1254 / ADR-054: atomic last-line guard so no store caller can create an
  -- enabled balloon tuple whose target is >= the new memory. Memory omitted
  -- ($3 NULL) or absent/disabled balloon state keeps historical behavior.
  AND (
      $3 IS NULL
      OR balloon_enabled IS NULL
      OR balloon_enabled = 0
      OR (
          balloon_size_bytes IS NOT NULL
          AND balloon_size_bytes >= 0
          AND $3 > balloon_size_bytes
      )
  )
"#;

const PATCH_VM_BALLOON_TARGET_SQL: &str = r#"
UPDATE vm_desired_state SET
    balloon_size_bytes = $2,
    desired_generation = $3,
    requested_by = $4,
    target_node_id = COALESCE($5, target_node_id),
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch')
WHERE vm_id = $1
  AND desired_generation <= $3
  AND balloon_enabled = 1
"#;

const PATCH_VM_METADATA_SQL: &str = r#"
UPDATE vms SET
    display_name = COALESCE($2, display_name),
    description = CASE WHEN $3 = 1 THEN $4 ELSE description END,
    labels = CASE WHEN $5 = 1 THEN $6 ELSE labels END,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch')
WHERE vm_id = $1
  AND EXISTS (SELECT 1 FROM live_vms WHERE vm_id = $1)
"#;

const PATCH_VM_METADATA_GENERATION_SQL: &str = r#"
UPDATE vm_desired_state SET
    desired_generation = $2,
    requested_by = $3,
    updated_by = $3,
    target_node_id = COALESCE($4, target_node_id),
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $5 / 1000.0, 'unixepoch')
WHERE vm_id = $1 AND desired_generation <= $2
"#;

const PATCH_VOLUME_ATTACHMENT_SQL: &str = r#"
INSERT INTO volume_desired_state (
    volume_id,
    desired_generation,
    desired_status,
    requested_by,
    updated_by,
    attached_vm_id,
    requested_at,
    updated_at,
    attachment_operation_id,
    attachment_id
)
SELECT
    $1,
    $2,
    $3,
    $4,
    $5,
    $6,
    strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch'),
    $8,
    $9
-- #792 review: the accept-time `live_vms` check in the service is not
-- transactional with this write, so re-check the VM's liveness inside the
-- same statement. A NULL target is a detach and always passes; an attach
-- only inserts/updates when the VM is not a succeeded-delete tombstone.
-- A SELECT that yields no row skips both the INSERT and the ON CONFLICT
-- update arm, so a racing delete cannot be overwritten.
WHERE $6 IS NULL
   OR EXISTS (SELECT 1 FROM live_vms WHERE vm_id = $6)
ON CONFLICT (volume_id) DO UPDATE SET
    desired_generation = EXCLUDED.desired_generation,
    desired_status = EXCLUDED.desired_status,
    requested_by = EXCLUDED.requested_by,
    updated_by = EXCLUDED.updated_by,
    attached_vm_id = EXCLUDED.attached_vm_id,
    -- #1081: evidence commits atomically with the attachment intent.
    attachment_operation_id = EXCLUDED.attachment_operation_id,
    -- #1203: durable online attachment identity commits in the same
    -- statement as the attachment pointer and its owning operation.
    attachment_id = EXCLUDED.attachment_id,
    requested_at = EXCLUDED.requested_at,
    updated_at = EXCLUDED.updated_at
WHERE volume_desired_state.desired_generation <= EXCLUDED.desired_generation
  -- #522 (review S1): never journal over a delete tombstone. The
  -- generations the control plane mints are wall-clock milliseconds,
  -- so the generation guard alone would always let a late-arriving
  -- attach/detach overwrite desired_status 'Deleting' and re-attach a
  -- volume whose backing the delete is concurrently reclaiming. IS
  -- NOT is NULL-safe: a NULL-status row passes the guard.
  AND volume_desired_state.desired_status IS NOT 'Deleting'
"#;

const PATCH_NETWORK_STATUS_SQL: &str = r#"
INSERT INTO network_desired_state (
    network_id,
    desired_generation,
    desired_status,
    requested_by,
    updated_by,
    requested_at,
    updated_at
)
VALUES (
    $1,
    $2,
    $3,
    $4,
    $5,
    strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch')
)
ON CONFLICT (network_id) DO UPDATE SET
    desired_generation = EXCLUDED.desired_generation,
    desired_status = EXCLUDED.desired_status,
    requested_by = EXCLUDED.requested_by,
    updated_by = EXCLUDED.updated_by,
    requested_at = EXCLUDED.requested_at,
    updated_at = EXCLUDED.updated_at
WHERE network_desired_state.desired_generation <= EXCLUDED.desired_generation
  -- #499 (the #522 review-S1 sibling-verb guard, network-shaped): the
  -- start/stop/restart mutation verbs journal wall-clock-millisecond
  -- generations, so the generation guard alone would always let a
  -- late-arriving status patch overwrite a 'Deleting' tombstone and
  -- resurrect a deleted network's intent. IS NOT is NULL-safe: a
  -- NULL-status row passes the guard.
  AND network_desired_state.desired_status IS NOT 'Deleting'
"#;

const PATCH_VOLUME_RESIZE_SQL: &str = r#"
INSERT INTO volume_desired_state (
    volume_id,
    desired_generation,
    desired_status,
    requested_by,
    updated_by,
    resize_to_bytes,
    resize_operation_id,
    requested_at,
    updated_at,
    attachment_id
)
VALUES (
    $1,
    $2,
    $3,
    $4,
    $5,
    $6,
    $8,
    strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch'),
    $9
)
ON CONFLICT (volume_id) DO UPDATE SET
    desired_generation = EXCLUDED.desired_generation,
    desired_status = EXCLUDED.desired_status,
    requested_by = EXCLUDED.requested_by,
    updated_by = EXCLUDED.updated_by,
    resize_to_bytes = EXCLUDED.resize_to_bytes,
    resize_operation_id = EXCLUDED.resize_operation_id,
    -- #1203: resize never clears or invents an attachment identity. It
    -- preserves the current durable identity; an online resize correlation
    -- may only backfill the exact identity already proven by the owning
    -- attachment operation.
    attachment_id = COALESCE(EXCLUDED.attachment_id, volume_desired_state.attachment_id),
    requested_at = EXCLUDED.requested_at,
    updated_at = EXCLUDED.updated_at
WHERE volume_desired_state.desired_generation <= EXCLUDED.desired_generation
  -- #522 (review S1): never journal over a delete tombstone (see
  -- PATCH_VOLUME_ATTACHMENT_SQL). The generation guard alone would
  -- always let a late-arriving resize overwrite desired_status
  -- 'Deleting' on a volume whose backing the delete is concurrently
  -- reclaiming.
  AND volume_desired_state.desired_status IS NOT 'Deleting'
  -- Row 16: a resize patch may claim an unowned marker or rewrite its own
  -- marker, but can never overwrite/clear a different owning operation's
  -- marker (including a legacy NULL patch clobbering an in-flight Core op).
  AND (
      volume_desired_state.resize_operation_id IS NULL
      OR volume_desired_state.resize_operation_id = EXCLUDED.resize_operation_id
  )
"#;

const PATCH_VOLUME_SNAPSHOT_SQL: &str = r#"
INSERT INTO volume_desired_state (
    volume_id,
    desired_generation,
    desired_status,
    requested_by,
    updated_by,
    snapshot_op,
    snapshot_name,
    snapshot_operation_id,
    requested_at,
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
    strftime('%Y-%m-%dT%H:%M:%SZ', $9 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $9 / 1000.0, 'unixepoch')
)
ON CONFLICT (volume_id) DO UPDATE SET
    desired_generation = EXCLUDED.desired_generation,
    desired_status = EXCLUDED.desired_status,
    requested_by = EXCLUDED.requested_by,
    updated_by = EXCLUDED.updated_by,
    snapshot_op = EXCLUDED.snapshot_op,
    snapshot_name = EXCLUDED.snapshot_name,
    snapshot_operation_id = EXCLUDED.snapshot_operation_id,
    requested_at = EXCLUDED.requested_at,
    updated_at = EXCLUDED.updated_at
WHERE volume_desired_state.desired_generation <= EXCLUDED.desired_generation
  -- #522 (review S1): never journal over a delete tombstone (see
  -- PATCH_VOLUME_ATTACHMENT_SQL). The generation guard alone would
  -- always let a late-arriving snapshot overwrite desired_status
  -- 'Deleting' on a volume whose backing the delete is concurrently
  -- reclaiming.
  AND volume_desired_state.desired_status IS NOT 'Deleting'
"#;

/// Read a volume's `volumes`-table summary (#380): the clone path uses it
/// to materialize the target volume row with the source's shape.
const GET_VOLUME_SUMMARY_SQL: &str = r#"
SELECT node_id, display_name, capacity_bytes, volume_kind, storage_class, owner_id,
       image_type, migratable, export_ref,
       max_bytes_per_sec, max_iops, max_bytes_burst, max_iops_burst
FROM volumes
WHERE volume_id = $1
"#;

/// Row shape returned by [`DesiredStateRepository::get_volume_summary`].
#[derive(sqlx::FromRow, Clone, Debug)]
pub struct VolumeSummaryRow {
    pub node_id: Option<String>,
    pub display_name: String,
    pub capacity_bytes: i64,
    pub volume_kind: Option<String>,
    pub storage_class: Option<String>,
    pub owner_id: Option<String>,
    pub image_type: String,
    pub migratable: bool,
    /// E07 portable-export linkage. NULL = legacy per-node mount-path
    /// dispatch; a clone copies this verbatim.
    pub export_ref: Option<String>,
    /// #1258: durable per-volume disk QoS (migration 0111); NULL means no
    /// QoS configured. A clone copies these verbatim.
    pub max_bytes_per_sec: Option<i64>,
    pub max_iops: Option<i64>,
    pub max_bytes_burst: Option<i64>,
    pub max_iops_burst: Option<i64>,
}

/// Row shape returned by
/// [`DesiredStateRepository::get_volume_attachment_state`].
#[derive(sqlx::FromRow, Clone, Debug, PartialEq, Eq)]
pub struct VolumeAttachmentStateRow {
    pub attached_vm_id: Option<String>,
    pub attachment_operation_id: Option<String>,
    /// #1203 durable online storage attachment identity; NULL for
    /// legacy/offline attachments and detached rows.
    pub attachment_id: Option<String>,
}

/// What the clone path knows BEFORE the write transaction opens (#384).
/// The source-derived shape fields (`capacity_bytes`, `volume_kind`,
/// `storage_class`, `owner_id`) are deliberately absent: they are read
/// from the source row INSIDE the transaction, under the same
/// `BEGIN IMMEDIATE` lock that guards the target insert, so a racing
/// resize of the source cannot split the read from the target write.
#[derive(Clone)]
pub struct CloneTargetSpec {
    pub target_volume_id: ResourceId,
    /// #979: the `CloneVolume` operation that creates this target. It is
    /// the durable incarnation identity: a replay may only adopt a target
    /// whose VDS row names this same operation, and the refusal discard may
    /// only delete it. Shape equality alone cannot distinguish this
    /// operation's earlier attempt from another operation that materialized
    /// the same source -> target afterwards.
    pub operation_id: OperationId,
    /// The node the target materializes on (the source's node; the
    /// operation record journals this same node — #381 placement).
    pub placement_node_id: Option<NodeId>,
    pub display_name: String,
    pub desired_generation: Generation,
    pub requested_by: Option<String>,
    pub requested_unix_ms: i64,
}

/// Outcome of [`DesiredStateRepository::materialize_clone_target`].
#[derive(Clone, Debug)]
pub struct CloneTargetMaterialization {
    /// The source row as read inside the write transaction — the shape
    /// the target was materialized from (or, on an idempotent replay,
    /// the source's current shape).
    pub source: VolumeSummaryRow,
    /// `false` when the target row already existed and was accepted as
    /// this operation's own earlier materialization (idempotent replay:
    /// nothing was written).
    pub created: bool,
}

#[derive(Clone)]
pub struct DesiredStateRepository {
    pool: StorePool,
}

impl DesiredStateRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// Persist a VM desired-state fragment.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). The
    /// desired-state transaction is opened either way; when a row is
    /// present it is enqueued as the transaction's last fallible
    /// statement, so the evidence commits with the fragment or not at
    /// all (a stale generation rolls both back).
    pub async fn upsert_vm(
        &self,
        input: &VmDesiredStateInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        if let Some(platform_uuid) = input.platform_uuid.as_deref() {
            chv_common::platform::validate_platform_uuid(platform_uuid).map_err(|reason| {
                StoreError::InvalidConfiguration {
                    reason: format!("invalid platform_uuid: {reason}"),
                }
            })?;
        }
        if let Some(balloon) = input.balloon {
            // #1254 review: the upsert writes `memory_bytes` verbatim, so a
            // balloon configuration without positive memory_bytes in the same
            // input has no valid effective memory to validate against. Refuse
            // before any transaction/write rather than persisting an unchecked
            // or incoherent device tuple.
            let Some(memory_bytes) = input.memory_bytes.filter(|memory| *memory > 0) else {
                return Err(StoreError::InvalidConfiguration {
                    reason: "invalid balloon: balloon requires positive VM memory_bytes"
                        .to_string(),
                });
            };
            balloon
                .validate_for_memory(memory_bytes as u64)
                .map_err(|reason| StoreError::InvalidConfiguration {
                    reason: format!("invalid balloon: {reason}"),
                })?;
        }
        let boot_order_json = input
            .boot_order
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| StoreError::InvalidConfiguration {
                reason: format!("invalid boot_order: {error}"),
            })?;
        let mut tx = self.pool.begin().await?;
        let generation = generation_to_i64(input.desired_generation)?;

        sqlx::query(UPSERT_VM_SQL)
            .bind(input.vm_id.as_str())
            .bind(input.node_id.as_ref().map(NodeId::as_str))
            .bind(&input.display_name)
            .bind(&input.tenant_id)
            .bind(&input.placement_policy)
            .bind(input.requested_unix_ms)
            .execute(&mut *tx)
            .await?;

        let result = sqlx::query(UPSERT_VM_DESIRED_STATE_SQL)
            .bind(input.vm_id.as_str())
            .bind(generation)
            .bind(&input.desired_status)
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(input.target_node_id.as_ref().map(NodeId::as_str))
            .bind(input.cpu_count)
            .bind(input.memory_bytes)
            .bind(&input.image_ref)
            .bind(&input.boot_mode)
            .bind(&input.desired_power_state)
            .bind(input.vsock_enabled)
            .bind(input.requested_unix_ms)
            .bind(input.platform_uuid.as_deref())
            .bind(input.boot.as_ref().map(|boot| boot.contract_version))
            .bind(input.boot.as_ref().map(|boot| boot.mode.as_str()))
            .bind(input.boot.as_ref().map(|boot| boot.ref_digest.as_str()))
            .bind(input.boot.as_ref().and_then(|boot| boot.cmdline.as_deref()))
            .bind(
                input
                    .boot
                    .as_ref()
                    .and_then(|boot| boot.kernel_release.as_deref()),
            )
            .bind(
                input
                    .boot
                    .as_ref()
                    .and_then(|boot| boot.ref_size_bytes)
                    .map(|size| size as i64),
            )
            .bind(
                input
                    .boot
                    .as_ref()
                    .and_then(|boot| boot.ref_media_type.as_deref()),
            )
            .bind(
                input
                    .boot
                    .as_ref()
                    .and_then(|boot| boot.ref_architecture.as_deref()),
            )
            .bind(input.balloon.map(|balloon| balloon.enabled))
            .bind(input.balloon.map(|balloon| balloon.size_bytes as i64))
            .bind(input.balloon.map(|balloon| balloon.deflate_on_oom))
            .bind(input.balloon.map(|balloon| balloon.free_page_reporting))
            .bind(boot_order_json.as_deref())
            .execute(&mut *tx)
            .await?;

        if result.rows_affected() == 0 {
            return Err(StoreError::StaleGeneration {
                entity: "vm",
                id: input.vm_id.to_string(),
                incoming: generation,
            });
        }

        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Return the VM's persisted platform UUID, assigning a fresh RFC-4122 v4
    /// UUID atomically when the row predates migration 0110 or was inserted
    /// directly with a NULL value. A persisted value is never regenerated.
    pub async fn ensure_vm_platform_uuid(&self, vm_id: &ResourceId) -> Result<String, StoreError> {
        let candidate = chv_common::platform::generate_platform_uuid();
        let persisted: Option<String> = sqlx::query_scalar(ENSURE_VM_PLATFORM_UUID_SQL)
            .bind(vm_id.as_str())
            .bind(&candidate)
            .fetch_optional(&self.pool)
            .await?;
        let persisted = persisted.ok_or_else(|| StoreError::NotFound {
            entity: "vm_desired_state",
            id: vm_id.to_string(),
        })?;
        chv_common::platform::validate_platform_uuid(&persisted).map_err(|reason| {
            StoreError::InvalidConfiguration {
                reason: format!("stored vm_desired_state.platform_uuid is invalid: {reason}"),
            }
        })?;
        Ok(persisted)
    }

    /// Persist a VM power-state intent fragment.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706 PR 6).
    /// When present, the intent patch and the outbox enqueue share one
    /// `BEGIN IMMEDIATE` transaction, so the evidence commits with the
    /// power-state change or not at all. Every other caller passes `None`
    /// and keeps the original autocommit statement byte-for-byte.
    pub async fn set_vm_power_state(
        &self,
        input: &VmPowerStatePatchInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                Self::set_vm_power_state_on(&mut conn, input).await
            }
            Some(audit) => {
                let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
                Self::set_vm_power_state_on(&mut tx, input).await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    async fn set_vm_power_state_on(
        conn: &mut sqlx::SqliteConnection,
        input: &VmPowerStatePatchInput,
    ) -> Result<(), StoreError> {
        let generation = generation_to_i64(input.desired_generation)?;
        let result = sqlx::query(PATCH_VM_POWER_STATE_SQL)
            .bind(input.vm_id.as_str())
            .bind(generation)
            .bind(&input.desired_status)
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(input.target_node_id.as_ref().map(NodeId::as_str))
            .bind(&input.desired_power_state)
            .bind(input.requested_unix_ms)
            .execute(&mut *conn)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
                    StoreError::NotFound {
                        entity: "vm",
                        id: input.vm_id.to_string(),
                    }
                }
                _ => StoreError::from(e),
            })?;
        if result.rows_affected() == 0 {
            return Err(StoreError::StaleGeneration {
                entity: "vm",
                id: input.vm_id.to_string(),
                incoming: generation,
            });
        }
        Ok(())
    }

    /// Persist a VM resource intent fragment.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the intent patch and the outbox enqueue share one
    /// `BEGIN IMMEDIATE` transaction, so the evidence commits with the
    /// resource change or not at all. Every other caller passes `None`
    /// and keeps the original autocommit statement byte-for-byte.
    pub async fn set_vm_resources(
        &self,
        input: &VmResourcesPatchInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                Self::set_vm_resources_on(&mut conn, input).await
            }
            Some(audit) => {
                let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
                Self::set_vm_resources_on(&mut tx, input).await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    async fn set_vm_resources_on(
        conn: &mut sqlx::SqliteConnection,
        input: &VmResourcesPatchInput,
    ) -> Result<(), StoreError> {
        let generation = generation_to_i64(input.desired_generation)?;
        let rows = sqlx::query(PATCH_VM_RESOURCES_SQL)
            .bind(input.vm_id.as_str())
            .bind(input.cpu_count)
            .bind(input.memory_bytes)
            .bind(generation)
            .bind(&input.requested_by)
            .bind(input.target_node_id.as_ref().map(NodeId::as_str))
            .bind(input.requested_unix_ms)
            .execute(&mut *conn)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
                    StoreError::NotFound {
                        entity: "vm",
                        id: input.vm_id.to_string(),
                    }
                }
                _ => StoreError::from(e),
            })?;
        if rows.rows_affected() == 0 {
            let row: Option<(i64, Option<i64>, Option<i64>)> = sqlx::query_as(
                "SELECT desired_generation, balloon_enabled, balloon_size_bytes \
                 FROM vm_desired_state WHERE vm_id = $1",
            )
            .bind(input.vm_id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
            if let Some((current_generation, balloon_enabled, balloon_size_bytes)) = row {
                if current_generation <= generation
                    && balloon_enabled == Some(1)
                    && input.memory_bytes.is_some()
                {
                    let reason = match balloon_size_bytes {
                        Some(size) if size >= 0 => format!(
                            "invalid balloon: balloon.size_bytes ({size}) must be less than VM memory_bytes ({})",
                            input.memory_bytes.unwrap_or_default()
                        ),
                        _ => "invalid balloon: enabled balloon is missing a valid balloon_size_bytes"
                            .to_string(),
                    };
                    return Err(StoreError::InvalidConfiguration { reason });
                }
                return Err(StoreError::StaleGeneration {
                    entity: "vm",
                    id: input.vm_id.to_string(),
                    incoming: generation,
                });
            }
            return Err(StoreError::NotFound {
                entity: "vm",
                id: input.vm_id.to_string(),
            });
        }
        Ok(())
    }

    /// Persist a live virtio-balloon target change on a VM that already has a
    /// configured balloon device. The presence/feature columns are never
    /// rewritten here; only `balloon_size_bytes` and the generation move.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706); when
    /// present the target patch and outbox enqueue share one transaction.
    pub async fn set_vm_balloon_target(
        &self,
        input: &VmBalloonTargetPatchInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        if let Some(audit) = audit {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
            Self::set_vm_balloon_target_on(&mut tx, input).await?;
            enqueue_adopted_row(&mut tx, audit).await?;
            tx.commit().await?;
            return Ok(());
        }
        let mut conn = self.pool.acquire().await?;
        Self::set_vm_balloon_target_on(&mut conn, input).await
    }

    async fn set_vm_balloon_target_on(
        conn: &mut sqlx::SqliteConnection,
        input: &VmBalloonTargetPatchInput,
    ) -> Result<(), StoreError> {
        let generation = generation_to_i64(input.desired_generation)?;
        let size_bytes = i64::try_from(input.balloon_size_bytes).map_err(|_| {
            StoreError::InvalidConfiguration {
                reason: format!(
                    "balloon target {} exceeds the signed 64-bit integer bound",
                    input.balloon_size_bytes
                ),
            }
        })?;
        let rows = sqlx::query(PATCH_VM_BALLOON_TARGET_SQL)
            .bind(input.vm_id.as_str())
            .bind(size_bytes)
            .bind(generation)
            .bind(&input.requested_by)
            .bind(input.target_node_id.as_ref().map(NodeId::as_str))
            .bind(input.requested_unix_ms)
            .execute(&mut *conn)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
                    StoreError::NotFound {
                        entity: "vm",
                        id: input.vm_id.to_string(),
                    }
                }
                _ => StoreError::from(e),
            })?;
        if rows.rows_affected() == 0 {
            let row: Option<(Option<i64>, i64)> = sqlx::query_as(
                "SELECT balloon_enabled, desired_generation FROM vm_desired_state WHERE vm_id = $1",
            )
            .bind(input.vm_id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
            return match row {
                Some((Some(1), _)) => Err(StoreError::StaleGeneration {
                    entity: "vm",
                    id: input.vm_id.to_string(),
                    incoming: generation,
                }),
                Some(_) => Err(StoreError::InvalidConfiguration {
                    reason: format!(
                        "vm {} has no configured virtio-balloon device; balloon target updates are refused",
                        input.vm_id
                    ),
                }),
                None => Err(StoreError::NotFound {
                    entity: "vm",
                    id: input.vm_id.to_string(),
                }),
            };
        }
        Ok(())
    }

    /// Persist an operator VM metadata update (`display_name`, `description`,
    /// `labels`) and advance the desired-state generation in one transaction.
    ///
    /// `display_name` is unchanged when `None`; `description` is unchanged
    /// when `None`, cleared by `Some(None)`, and replaced by `Some(Some(_))`;
    /// `labels` is unchanged when `None` and replaced wholesale when `Some`.
    /// The write is fenced to live VMs and the caller's generation.
    pub async fn set_vm_metadata(
        &self,
        input: &VmMetadataPatchInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        // The projection and desired-state generation must commit together:
        // a stale-generation refusal after the `vms` UPDATE must roll back
        // the metadata write, whether or not an audit row is attached.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        Self::set_vm_metadata_on(&mut tx, input).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn set_vm_metadata_on(
        conn: &mut sqlx::SqliteConnection,
        input: &VmMetadataPatchInput,
    ) -> Result<(), StoreError> {
        let generation = generation_to_i64(input.desired_generation)?;
        let labels_json = input
            .labels
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| StoreError::Conflict {
                entity: "vm",
                id: input.vm_id.to_string(),
                reason: format!("failed to serialize vm labels: {e}"),
            })?;
        let (set_description, description, set_labels, labels) =
            match (&input.description, labels_json) {
                (Some(description), labels) => (
                    1_i64,
                    description.clone(),
                    labels.is_some() as i64,
                    labels.unwrap_or_default(),
                ),
                (None, labels) => (
                    0_i64,
                    None,
                    labels.is_some() as i64,
                    labels.unwrap_or_default(),
                ),
            };
        let rows = sqlx::query(PATCH_VM_METADATA_SQL)
            .bind(input.vm_id.as_str())
            .bind(&input.display_name)
            .bind(set_description)
            .bind(&description)
            .bind(set_labels)
            .bind(&labels)
            .bind(input.requested_unix_ms)
            .execute(&mut *conn)
            .await?;
        if rows.rows_affected() == 0 {
            let live: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM live_vms WHERE vm_id = $1)")
                    .bind(input.vm_id.as_str())
                    .fetch_one(&mut *conn)
                    .await?;
            if live {
                return Err(StoreError::StaleGeneration {
                    entity: "vm",
                    id: input.vm_id.to_string(),
                    incoming: generation,
                });
            }
            return Err(StoreError::NotFound {
                entity: "vm",
                id: input.vm_id.to_string(),
            });
        }
        let generation_rows = sqlx::query(PATCH_VM_METADATA_GENERATION_SQL)
            .bind(input.vm_id.as_str())
            .bind(generation)
            .bind(&input.requested_by)
            .bind(input.target_node_id.as_ref().map(NodeId::as_str))
            .bind(input.requested_unix_ms)
            .execute(&mut *conn)
            .await?;
        if generation_rows.rows_affected() == 0 {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM vm_desired_state WHERE vm_id = $1)",
            )
            .bind(input.vm_id.as_str())
            .fetch_one(&mut *conn)
            .await?;
            if exists {
                return Err(StoreError::StaleGeneration {
                    entity: "vm",
                    id: input.vm_id.to_string(),
                    incoming: generation,
                });
            }
            return Err(StoreError::NotFound {
                entity: "vm",
                id: input.vm_id.to_string(),
            });
        }
        Ok(())
    }

    /// Persist a volume desired-state fragment.
    ///
    /// Marker columns (`snapshot_op`, `snapshot_name`,
    /// `snapshot_operation_id`) are deliberately ignored: marker mutation is
    /// owned exclusively by lifecycle snapshot-family patches (#993/#996), so
    /// an agent fragment can neither create an ownerless marker nor overwrite
    /// a live operation's marker.
    ///
    /// `audit` follows [`Self::upsert_vm`]: when present the row is
    /// enqueued inside the desired-state transaction, so a stale
    /// generation commits neither the fragment nor its evidence.
    pub async fn upsert_volume(
        &self,
        input: &VolumeDesiredStateInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let generation = generation_to_i64(input.desired_generation)?;

        sqlx::query(UPSERT_VOLUME_SQL)
            .bind(input.volume_id.as_str())
            .bind(input.node_id.as_ref().map(NodeId::as_str))
            .bind(&input.display_name)
            .bind(input.capacity_bytes)
            .bind(&input.volume_kind)
            .bind(&input.storage_class)
            .bind(&input.owner_id)
            .bind(input.requested_unix_ms)
            .bind(input.image_type.as_deref())
            .bind(input.migratable)
            .bind(input.export_ref.as_deref())
            .bind(input.max_bytes_per_sec)
            .bind(input.max_iops)
            .bind(input.max_bytes_burst)
            .bind(input.max_iops_burst)
            .execute(&mut *tx)
            .await?;

        let result = sqlx::query(UPSERT_VOLUME_DESIRED_STATE_SQL)
            .bind(input.volume_id.as_str())
            .bind(generation)
            .bind(&input.desired_status)
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(input.attached_vm_id.as_ref().map(ResourceId::as_str))
            .bind(&input.attachment_mode)
            .bind(&input.device_name)
            .bind(input.read_only)
            .bind(input.resize_to_bytes)
            .bind(
                input
                    .clone_source_volume_id
                    .as_ref()
                    .map(ResourceId::as_str),
            )
            .bind(input.requested_unix_ms)
            .execute(&mut *tx)
            .await?;

        if result.rows_affected() == 0 {
            return Err(StoreError::StaleGeneration {
                entity: "volume",
                id: input.volume_id.to_string(),
                incoming: generation,
            });
        }

        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// #522 (review S1): disambiguate a blocked volume-desired-state
    /// patch UPSERT. The conflict arms of the three mutation-verb
    /// patches (attach/detach, resize, snapshot) refuse to journal
    /// over a `'Deleting'` tombstone at the SQL level; this helper
    /// turns that block into a loud [`StoreError::Conflict`] (gRPC
    /// ALREADY_EXISTS / HTTP 409 through the BFF's `map_ack`, the
    /// #384 precedent) instead of the pre-existing stale-generation
    /// refusal, so a client racing a delete sees *why* the mutation
    /// was refused. The wall-clock generations the control plane
    /// mints would otherwise always beat the tombstone's small
    /// integer, letting a late-arriving mutation re-attach (or
    /// re-flag) a volume whose backing the delete is concurrently
    /// reclaiming.
    ///
    /// The general [`Self::upsert_volume`] path (agent-fragment
    /// reconcile) needs no such guard: the delete tombstone reserves a
    /// generation above the row's current maximum from the durable
    /// sequence (#972), and the delete's agent handler evicts the volume
    /// from its cache, so any fragment still in flight carries a
    /// generation the existing `<=` guard already refuses.
    /// Refuse a volume patch against a `Deleting` tombstone on an explicit
    /// connection.
    ///
    /// The adopted [`Self::set_volume_snapshot`], [`Self::set_volume_attachment`],
    /// and [`Self::set_volume_resize`] paths must run this check
    /// on the SAME connection that holds its `BEGIN IMMEDIATE` write
    /// transaction. The pool-level helper would acquire a *second*
    /// connection while the first still holds the write lock: that costs a
    /// connection per in-flight adopted mutation (the shipped configs allow
    /// four, so concurrent mutations can stall waiting for one), and on
    /// SQLite's shared-cache in-memory test database the second
    /// connection's read blocks on the held write lock. Running the check on
    /// the held connection needs no extra connection and observes exactly
    /// the row state the patch saw.
    async fn refuse_volume_patch_if_deleting_on(
        conn: &mut sqlx::SqliteConnection,
        volume_id: &ResourceId,
        generation: i64,
    ) -> Result<(), StoreError> {
        let status: Option<Option<String>> = sqlx::query_scalar(
            "SELECT desired_status FROM volume_desired_state WHERE volume_id = $1",
        )
        .bind(volume_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        if matches!(&status, Some(Some(status)) if status == "Deleting") {
            return Err(StoreError::Conflict {
                entity: "volume",
                id: volume_id.to_string(),
                reason: "volume is deleting; the mutation verb was refused".into(),
            });
        }
        Err(StoreError::StaleGeneration {
            entity: "volume",
            id: volume_id.to_string(),
            incoming: generation,
        })
    }

    /// Persist a volume attachment intent.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). The
    /// patch, its tombstone/liveness checks, the durable #1203 attachment
    /// identity derivation, and the outbox enqueue share one
    /// `BEGIN IMMEDIATE` transaction, so the evidence and identity commit
    /// with the attachment change or not at all.
    ///
    /// The durable online `attachment_id` is derived inside that transaction
    /// from the owning `operations` row named by `attachment_operation_id`
    /// when it is an online `AttachVolume`. Legacy/offline attaches persist
    /// NULL (the historical `volume_id` identity); detaches clear the
    /// durable identity. An existing same-operation replay may only rewrite
    /// the exact identity/pointer it already persisted, never overwrite it.
    pub async fn set_volume_attachment(
        &self,
        input: &VolumeAttachmentPatchInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        self.set_volume_attachment_inner(input, None, audit).await
    }

    /// Additive #1203 entry point for callers that already hold an explicit
    /// durable online attachment id. The id must match the owning online
    /// `AttachVolume` operation correlation exactly; legacy/offline patches
    /// continue to use [`Self::set_volume_attachment`] and store NULL.
    pub async fn set_volume_attachment_with_identity(
        &self,
        input: &VolumeAttachmentPatchInput,
        attachment_id: &str,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        self.set_volume_attachment_inner(input, Some(attachment_id), audit)
            .await
    }

    async fn set_volume_attachment_inner(
        &self,
        input: &VolumeAttachmentPatchInput,
        expected_attachment_id: Option<&str>,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        Self::set_volume_attachment_on(&mut tx, input, expected_attachment_id).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    fn canonical_attachment_operation_id(raw: Option<&str>) -> Result<Option<String>, StoreError> {
        let Some(raw) = raw else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: "attachment_operation_id must not be empty".into(),
            });
        }
        Ok(Some(trimmed.to_string()))
    }

    async fn resolve_attachment_identity_for_patch_on(
        conn: &mut sqlx::SqliteConnection,
        input: &VolumeAttachmentPatchInput,
        operation_id: Option<&str>,
        expected_attachment_id: Option<&str>,
    ) -> Result<Option<String>, StoreError> {
        let invalid = |reason: String| StoreError::InvalidConfiguration { reason };
        let Some(vm_id) = input.attached_vm_id.as_ref().map(ResourceId::as_str) else {
            if expected_attachment_id.is_some() {
                return Err(invalid(format!(
                    "detach for volume {} cannot carry a durable attachment_id",
                    input.volume_id
                )));
            }
            return Ok(None);
        };
        if let Some(expected) = expected_attachment_id {
            if expected.trim() != expected || !chv_common::is_safe_id(expected) {
                return Err(invalid(format!(
                    "durable attachment_id {expected:?} for volume {} is malformed",
                    input.volume_id
                )));
            }
            if expected == input.volume_id.as_str() {
                return Err(invalid(format!(
                    "durable attachment_id for volume {} must not equal volume_id",
                    input.volume_id
                )));
            }
        }
        let Some(operation_id) = operation_id else {
            if expected_attachment_id.is_some() {
                return Err(invalid(format!(
                    "durable attachment_id for volume {} requires an owning AttachVolume \
                     operation",
                    input.volume_id
                )));
            }
            return Ok(None);
        };
        let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT operation_type, resource_id, correlation_id \
             FROM operations WHERE operation_id = ?1",
        )
        .bind(operation_id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((operation_type, resource_id, correlation_id)) = row else {
            if expected_attachment_id.is_some() {
                return Err(invalid(format!(
                    "durable attachment_id for volume {} references missing attachment \
                     operation '{operation_id}'",
                    input.volume_id
                )));
            }
            // Preserve historical behavior for callers that write an
            // operation marker before (or without) the operation row; the
            // resolver still fails closed on the dangling pointer.
            return Ok(None);
        };
        if operation_type != "AttachVolume" {
            return Err(invalid(format!(
                "volume {} attachment operation '{operation_id}' has type \
                 '{operation_type}', not AttachVolume",
                input.volume_id
            )));
        }
        if resource_id.as_deref() != Some(input.volume_id.as_str()) {
            return Err(invalid(format!(
                "volume {} attachment operation '{operation_id}' is for resource {:?}",
                input.volume_id, resource_id
            )));
        }
        let correlation = correlation_id.ok_or_else(|| {
            invalid(format!(
                "volume {} attachment operation '{operation_id}' has no correlation payload",
                input.volume_id
            ))
        })?;
        let payload = attach_dispatch_payload(&correlation).map_err(|_| {
            invalid(format!(
                "volume {} attachment operation '{operation_id}' has malformed correlation \
                 payload",
                input.volume_id
            ))
        })?;
        if payload.vm_id != vm_id {
            return Err(invalid(format!(
                "volume {} attachment operation '{operation_id}' targets vm '{}', not '{vm_id}'",
                input.volume_id, payload.vm_id
            )));
        }
        if payload.online {
            if payload.authority != Some(crate::AUTHORITY_MODE_CORE_MANAGED) {
                return Err(invalid(format!(
                    "online AttachVolume operation '{operation_id}' for volume {} lacks exact \
                     'core-managed' attach authority",
                    input.volume_id
                )));
            }
            let attachment_id = payload.attachment_id.ok_or_else(|| {
                invalid(format!(
                    "online AttachVolume operation '{operation_id}' for volume {} has no \
                     explicit attachment_id",
                    input.volume_id
                ))
            })?;
            if attachment_id == input.volume_id.as_str() {
                return Err(invalid(format!(
                    "online AttachVolume operation '{operation_id}' for volume {} reuses \
                     volume_id as attachment_id",
                    input.volume_id
                )));
            }
            if let Some(expected) = expected_attachment_id {
                if expected != attachment_id {
                    return Err(invalid(format!(
                        "durable attachment_id '{expected}' for volume {} does not match \
                         online AttachVolume operation '{operation_id}' attachment_id \
                         '{attachment_id}'",
                        input.volume_id
                    )));
                }
            }
            Ok(Some(attachment_id.to_string()))
        } else {
            if let Some(expected) = expected_attachment_id {
                return Err(invalid(format!(
                    "durable attachment_id '{expected}' for volume {} conflicts with offline \
                     AttachVolume operation '{operation_id}'",
                    input.volume_id
                )));
            }
            Ok(None)
        }
    }

    async fn set_volume_attachment_on(
        conn: &mut sqlx::SqliteConnection,
        input: &VolumeAttachmentPatchInput,
        expected_attachment_id: Option<&str>,
    ) -> Result<(), StoreError> {
        let generation = generation_to_i64(input.desired_generation)?;
        // Normalize the owning operation marker once so writes, lookups, and
        // same-operation replay comparisons all use the same canonical id.
        let operation_id =
            Self::canonical_attachment_operation_id(input.attachment_operation_id.as_deref())?;
        let attachment_id = Self::resolve_attachment_identity_for_patch_on(
            conn,
            input,
            operation_id.as_deref(),
            expected_attachment_id,
        )
        .await?;

        // Replay protection: a same-operation rewrite may backfill an older
        // NULL identity, but it must never retarget the attachment or
        // overwrite a different persisted identity. Historical rows may
        // carry an untrimmed marker, so compare canonical trimmed ids.
        let existing: Option<(Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT attached_vm_id, attachment_operation_id, attachment_id \
             FROM volume_desired_state WHERE volume_id = ?1",
        )
        .bind(input.volume_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        if let Some((existing_vm, existing_operation, existing_identity)) = existing {
            let existing_operation = existing_operation
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty());
            if operation_id.is_some() && existing_operation == operation_id.as_deref() {
                let input_vm = input.attached_vm_id.as_ref().map(ResourceId::as_str);
                if existing_vm.as_deref() != input_vm {
                    return Err(StoreError::InvalidConfiguration {
                        reason: format!(
                            "replay of attachment operation {:?} for volume {} cannot retarget \
                             attached vm from {:?} to {:?}",
                            operation_id, input.volume_id, existing_vm, input_vm
                        ),
                    });
                }
                if let Some(existing_identity) = existing_identity.as_deref() {
                    if attachment_id.as_deref() != Some(existing_identity) {
                        return Err(StoreError::InvalidConfiguration {
                            reason: format!(
                                "replay of attachment operation {:?} for volume {} cannot \
                                 overwrite durable attachment_id '{existing_identity}' with \
                                 {:?}",
                                operation_id, input.volume_id, attachment_id
                            ),
                        });
                    }
                }
            }
        }

        let result = sqlx::query(PATCH_VOLUME_ATTACHMENT_SQL)
            .bind(input.volume_id.as_str())
            .bind(generation)
            .bind(&input.desired_status)
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(input.attached_vm_id.as_ref().map(ResourceId::as_str))
            .bind(input.requested_unix_ms)
            .bind(operation_id.as_deref())
            .bind(attachment_id.as_deref())
            .execute(&mut *conn)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
                    let (entity, id) = if input.attached_vm_id.is_some() {
                        (
                            "vm",
                            input
                                .attached_vm_id
                                .as_ref()
                                .map(|vm| vm.to_string())
                                .unwrap_or_default(),
                        )
                    } else {
                        ("volume", input.volume_id.to_string())
                    };
                    StoreError::NotFound { entity, id }
                }
                _ => StoreError::from(e),
            })?;
        if result.rows_affected() == 0 {
            // #792 review: the statement also refuses to write an
            // attachment when the target VM is not in `live_vms` (a
            // succeeded-delete tombstone, or no such VM). The write is
            // already refused by the guard above; this lookup only picks
            // the right error class. Report it as a missing VM rather than
            // a stale generation so the service can surface NotFound.
            if let Some(vm_id) = input.attached_vm_id.as_ref() {
                let live: Option<i64> =
                    sqlx::query_scalar("SELECT 1 FROM live_vms WHERE vm_id = $1")
                        .bind(vm_id.as_str())
                        .fetch_optional(&mut *conn)
                        .await?;
                if live.is_none() {
                    return Err(StoreError::NotFound {
                        entity: "vm",
                        id: vm_id.to_string(),
                    });
                }
            }
            // #522 (review S1): a 'Deleting' tombstone blocks the
            // conflict arm (see the SQL) — refuse loudly instead of
            // reporting a stale generation. Runs on the same connection so
            // the adopted transaction never opens a second one while it
            // holds the write lock.
            return Self::refuse_volume_patch_if_deleting_on(conn, &input.volume_id, generation)
                .await;
        }
        Ok(())
    }

    /// Persist a volume resize intent.
    ///
    /// Row 16 mirrors the snapshot-family serialisation for Core-managed
    /// resize: a non-retryable terminal operation replay writes nothing, and
    /// a second live resize owner for the same volume is refused with a
    /// conflict. Legacy patches (`resize_operation_id = None`) keep their
    /// historical generation-fenced upsert.
    ///
    /// #1203: resize preserves the durable online `attachment_id` in the same
    /// statement as the resize intent/marker. When the owning operation is an
    /// online `ResizeVolume`, its correlation attachment_id must match the
    /// durable identity already proven by the attachment operation (or
    /// backfill the pre-0120 NULL column from that exact match); a mismatch or
    /// malformed correlation fails closed without writing the resize.
    ///
    /// Returns `true` when the patch was written (including an idempotent
    /// same-owner rewrite) and `false` for a non-retryable terminal replay.
    ///
    /// `audit` follows [`Self::set_volume_attachment`].
    pub async fn set_volume_resize(
        &self,
        input: &VolumeResizePatchInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let written = Self::set_volume_resize_on(&mut tx, input).await?;
        if written {
            if let Some(audit) = audit {
                enqueue_adopted_row(&mut tx, audit).await?;
            }
        }
        tx.commit().await?;
        Ok(written)
    }

    async fn resolve_resize_attachment_identity_on(
        conn: &mut sqlx::SqliteConnection,
        input: &VolumeResizePatchInput,
        correlation_id: Option<&str>,
    ) -> Result<Option<String>, StoreError> {
        let invalid = |reason: String| StoreError::InvalidConfiguration { reason };
        let Some(correlation_id) = correlation_id else {
            return Ok(None);
        };
        let parsed = resize_identity_correlation(correlation_id).map_err(|_| {
            invalid(format!(
                "resize operation {:?} for volume {} has malformed correlation payload",
                input.resize_operation_id, input.volume_id
            ))
        })?;
        let Some(online_attachment_id) = parsed.online_attachment_id else {
            // Offline/legacy resize never invents or clears attachment
            // identity; the SQL COALESCE preserves the existing column.
            return Ok(None);
        };
        if online_attachment_id == input.volume_id.as_str() {
            return Err(invalid(format!(
                "online ResizeVolume operation {:?} for volume {} reuses volume_id as \
                 attachment_id",
                input.resize_operation_id, input.volume_id
            )));
        }
        let Some(attached_vm_id) = parsed.attached_vm_id else {
            return Err(invalid(format!(
                "online ResizeVolume operation {:?} for volume {} has no attached_vm_id",
                input.resize_operation_id, input.volume_id
            )));
        };
        type VdsIdentityRow = (Option<String>, Option<String>, Option<String>);
        let row: Option<VdsIdentityRow> = sqlx::query_as(
            "SELECT attached_vm_id, attachment_operation_id, attachment_id \
             FROM volume_desired_state WHERE volume_id = ?1",
        )
        .bind(input.volume_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        let Some((stored_vm, attachment_operation_id, durable_attachment_id)) = row else {
            return Err(invalid(format!(
                "online ResizeVolume operation {:?} for volume {} has no durable attachment \
                 desired state",
                input.resize_operation_id, input.volume_id
            )));
        };
        if stored_vm.as_deref() != Some(attached_vm_id) {
            return Err(invalid(format!(
                "online ResizeVolume operation {:?} for volume {} targets vm '{}', but durable \
                 desired state is attached to {:?}",
                input.resize_operation_id, input.volume_id, attached_vm_id, stored_vm
            )));
        }
        if let Some(durable_attachment_id) = durable_attachment_id.as_deref() {
            if durable_attachment_id != online_attachment_id {
                return Err(invalid(format!(
                    "online ResizeVolume operation {:?} for volume {} attachment_id '{}' \
                     does not match durable attachment_id '{durable_attachment_id}'",
                    input.resize_operation_id, input.volume_id, online_attachment_id
                )));
            }
        }
        // A legacy/offline attachment row has neither a durable identity nor
        // an owning attachment operation. Preserve its historical volume_id
        // fallback rather than inventing a durable id from the resize
        // correlation. A row that claims a durable identity without its
        // owning attachment operation, or has an owning operation, must
        // prove the exact same online identity below.
        let Some(operation_id) = attachment_operation_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            if durable_attachment_id.is_some() {
                return Err(invalid(format!(
                    "online ResizeVolume operation {:?} for volume {} has durable \
                     attachment_id without an owning attachment operation",
                    input.resize_operation_id, input.volume_id
                )));
            }
            return Ok(None);
        };
        let attachment_operation: Option<(String, Option<String>, Option<String>)> =
            sqlx::query_as(
                "SELECT operation_type, resource_id, correlation_id \
                 FROM operations WHERE operation_id = ?1",
            )
            .bind(operation_id)
            .fetch_optional(&mut *conn)
            .await?;
        let Some((operation_type, resource_id, correlation)) = attachment_operation else {
            return Err(invalid(format!(
                "online ResizeVolume operation {:?} for volume {} references missing \
                 attachment operation '{operation_id}'",
                input.resize_operation_id, input.volume_id
            )));
        };
        if operation_type != "AttachVolume"
            || resource_id.as_deref() != Some(input.volume_id.as_str())
        {
            return Err(invalid(format!(
                "online ResizeVolume operation {:?} for volume {} references invalid \
                 attachment operation '{operation_id}' ({operation_type}, resource {:?})",
                input.resize_operation_id, input.volume_id, resource_id
            )));
        }
        let correlation = correlation.ok_or_else(|| {
            invalid(format!(
                "online ResizeVolume operation {:?} for volume {} references attachment \
                 operation '{operation_id}' with no correlation payload",
                input.resize_operation_id, input.volume_id
            ))
        })?;
        let payload = attach_dispatch_payload(&correlation).map_err(|_| {
            invalid(format!(
                "online ResizeVolume operation {:?} for volume {} references attachment \
                 operation '{operation_id}' with malformed correlation payload",
                input.resize_operation_id, input.volume_id
            ))
        })?;
        if payload.vm_id != attached_vm_id {
            return Err(invalid(format!(
                "online ResizeVolume operation {:?} for volume {} references attachment \
                 operation '{operation_id}' targeting vm '{}'",
                input.resize_operation_id, input.volume_id, payload.vm_id
            )));
        }
        if !payload.online {
            return Err(invalid(format!(
                "online ResizeVolume operation {:?} for volume {} requires an online \
                 AttachVolume operation, but '{operation_id}' is offline",
                input.resize_operation_id, input.volume_id
            )));
        }
        if payload.authority != Some(crate::AUTHORITY_MODE_CORE_MANAGED) {
            return Err(invalid(format!(
                "online ResizeVolume operation {:?} for volume {} requires an online \
                 AttachVolume operation '{operation_id}' with exact 'core-managed' authority",
                input.resize_operation_id, input.volume_id
            )));
        }
        let attachment_id = payload.attachment_id.ok_or_else(|| {
            invalid(format!(
                "online AttachVolume operation '{operation_id}' for volume {} has no \
                 explicit attachment_id",
                input.volume_id
            ))
        })?;
        if attachment_id == input.volume_id.as_str() {
            return Err(invalid(format!(
                "online AttachVolume operation '{operation_id}' for volume {} reuses \
                 volume_id as attachment_id",
                input.volume_id
            )));
        }
        if attachment_id != online_attachment_id {
            return Err(invalid(format!(
                "online ResizeVolume operation {:?} for volume {} attachment_id '{}' \
                 does not match online AttachVolume operation '{operation_id}' \
                 attachment_id '{attachment_id}'",
                input.resize_operation_id, input.volume_id, online_attachment_id
            )));
        }
        Ok(Some(
            durable_attachment_id.unwrap_or_else(|| online_attachment_id.to_string()),
        ))
    }

    async fn set_volume_resize_on(
        conn: &mut sqlx::SqliteConnection,
        input: &VolumeResizePatchInput,
    ) -> Result<bool, StoreError> {
        let generation = generation_to_i64(input.desired_generation)?;
        let mut attachment_identity: Option<String> = None;
        if let Some(owner) = input.resize_operation_id.as_deref() {
            type ResizeOperationRow = (
                String,
                Option<String>,
                String,
                Option<String>,
                Option<String>,
            );
            let row: Option<ResizeOperationRow> = sqlx::query_as(
                "SELECT status, error_code, operation_type, resource_id, correlation_id \
                     FROM operations WHERE operation_id = ?1",
            )
            .bind(owner)
            .fetch_optional(&mut *conn)
            .await?;
            if let Some((status, error_code, operation_type, resource_id, correlation_id)) = row {
                let not_retryable = matches!(
                    status.as_str(),
                    "Succeeded" | "Rejected" | "Cancelled" | "Stale" | "Conflict"
                ) || (status == "Failed"
                    && error_code.as_deref() == Some("NODE_REMOVED"));
                if not_retryable {
                    return Ok(false);
                }
                if operation_type != "ResizeVolume" {
                    return Err(StoreError::InvalidConfiguration {
                        reason: format!(
                            "volume {} resize operation '{owner}' has type \
                             '{operation_type}', not ResizeVolume",
                            input.volume_id
                        ),
                    });
                }
                if resource_id.as_deref() != Some(input.volume_id.as_str()) {
                    return Err(StoreError::InvalidConfiguration {
                        reason: format!(
                            "volume {} resize operation '{owner}' is for resource {:?}",
                            input.volume_id, resource_id
                        ),
                    });
                }
                attachment_identity = Self::resolve_resize_attachment_identity_on(
                    conn,
                    input,
                    correlation_id.as_deref(),
                )
                .await?;
            }
            // Only one live resize owner per volume. A legacy NULL owner is
            // not this operation and is refused rather than silently
            // re-owned; a same-owner retry is an idempotent rewrite.
            let marker: Option<Option<String>> = sqlx::query_scalar(
                "SELECT resize_operation_id FROM volume_desired_state WHERE volume_id = ?1",
            )
            .bind(input.volume_id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
            if let Some(Some(existing_owner)) = marker {
                if existing_owner != owner {
                    return Err(StoreError::Conflict {
                        entity: "volume",
                        id: input.volume_id.to_string(),
                        reason: "a resize operation is already in flight for this volume".into(),
                    });
                }
            }
        } else {
            // A legacy resize has no operation owner. It keeps historical
            // last-writer-wins legacy semantics, but must not clear or take
            // over a Core-managed operation's durable marker.
            let marker: Option<Option<String>> = sqlx::query_scalar(
                "SELECT resize_operation_id FROM volume_desired_state WHERE volume_id = ?1",
            )
            .bind(input.volume_id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
            if let Some(Some(existing_owner)) = marker {
                return Err(StoreError::Conflict {
                    entity: "volume",
                    id: input.volume_id.to_string(),
                    reason: format!(
                        "resize operation {existing_owner} is already in flight for this volume"
                    ),
                });
            }
        }
        let result = sqlx::query(PATCH_VOLUME_RESIZE_SQL)
            .bind(input.volume_id.as_str())
            .bind(generation)
            .bind(&input.desired_status)
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(input.resize_to_bytes)
            .bind(input.requested_unix_ms)
            .bind(&input.resize_operation_id)
            .bind(attachment_identity.as_deref())
            .execute(&mut *conn)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
                    StoreError::NotFound {
                        entity: "volume",
                        id: input.volume_id.to_string(),
                    }
                }
                _ => StoreError::from(e),
            })?;
        if result.rows_affected() == 0 {
            // Row 16: distinguish a competing resize marker owner from a stale
            // generation or delete tombstone. The SQL fence above guarantees
            // the marker was not clobbered either way.
            let existing_owner: Option<Option<String>> = sqlx::query_scalar(
                "SELECT resize_operation_id FROM volume_desired_state WHERE volume_id = ?1",
            )
            .bind(input.volume_id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
            if let Some(Some(existing_owner)) = existing_owner {
                if input.resize_operation_id.as_deref() != Some(existing_owner.as_str()) {
                    return Err(StoreError::Conflict {
                        entity: "volume",
                        id: input.volume_id.to_string(),
                        reason: format!(
                            "resize operation {existing_owner} is already in flight for this volume"
                        ),
                    });
                }
            }
            // #522 (review S1): a 'Deleting' tombstone blocks the
            // conflict arm (see the SQL) — refuse loudly instead of
            // reporting a stale generation. Same-connection check (see
            // `set_volume_attachment_on`).
            return Self::refuse_volume_patch_if_deleting_on(conn, &input.volume_id, generation)
                .await
                .map(|()| true);
        }
        Ok(true)
    }

    /// Persist a volume snapshot-family intent fragment (create, restore,
    /// or delete).
    ///
    /// Snapshot-family accepts are serialised per volume (#996): inside one
    /// `BEGIN IMMEDIATE` transaction this method reads the volume's live
    /// marker and refuses with [`StoreError::Conflict`]
    /// (ALREADY_EXISTS / 409) when a different operation still owns it. A
    /// same-owner replay of a live accepted operation is an idempotent
    /// rewrite; a replay of a non-retryable terminal operation
    /// (`Succeeded`/`Rejected`/`Cancelled`/`Stale`/`Conflict`, or
    /// `Failed/NODE_REMOVED`) writes nothing, while a retryable `Failed`
    /// (e.g. `INTENT_PERSISTENCE_FAILED`) persists its intent and re-conflicts
    /// if another live owner holds the marker. Sibling attach/resize patches
    /// do not touch any marker column.
    ///
    /// The marker is owned by `snapshot_operation_id` (#993/#996), not the
    /// mutable `desired_generation`, so the terminal clear is fenced on the
    /// owning operation identity. The operation-status read, the marker read
    /// and the patch share that one `BEGIN IMMEDIATE` transaction, so a
    /// terminal writer cannot interleave between the check and the write.
    ///
    /// The same transaction binds the marker name to the operation's recorded
    /// name: when the owning `operations.correlation_id` is non-NULL, its
    /// canonical [`snapshot_name_from_correlation`] must equal the patch's
    /// `snapshot_name`, otherwise the patch is refused with
    /// [`StoreError::SnapshotNameMismatch`] and writes nothing. The variant is
    /// deliberately not [`StoreError::Conflict`]: the refusal is a stale
    /// request, not live-owner contention, so the service must not terminalise
    /// the shared operation. This closes the concurrent NULL-correlation replay
    /// race: whichever replay wins the NULL-only backfill, the loser's marker
    /// write can no longer commit a name that diverges from
    /// `operations.correlation_id` (which the terminal clear derives from). A
    /// NULL `correlation_id` keeps the legacy backfill.
    ///
    /// Returns `true` when the patch was written (including an idempotent
    /// same-owner rewrite or a retryable `Failed` accept) and `false` for a
    /// non-retryable terminal-operation replay, which is a pure no-op.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706 PR 4).
    /// When present, the intent patch, its `'Deleting'`-tombstone check,
    /// and the outbox enqueue share the transaction, so the evidence commits
    /// with the snapshot/restore/delete intent or not at all. A no-op replay
    /// enqueues nothing: the adapter records it on the direct audit path.
    pub async fn set_volume_snapshot(
        &self,
        input: &VolumeSnapshotPatchInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let written = Self::set_volume_snapshot_on(&mut tx, input).await?;
        if written {
            if let Some(audit) = audit {
                enqueue_adopted_row(&mut tx, audit).await?;
            }
        }
        tx.commit().await?;
        Ok(written)
    }

    async fn set_volume_snapshot_on(
        conn: &mut sqlx::SqliteConnection,
        input: &VolumeSnapshotPatchInput,
    ) -> Result<bool, StoreError> {
        let generation = generation_to_i64(input.desired_generation)?;

        // #993: a replay of an operation that the accept path will not
        // re-accept must not write marker state. Its terminal transition has
        // already run, so a marker re-stamped with that operation's id could
        // never be cleared and migration preflight would refuse the volume
        // forever. It could also overwrite a newer live owner's marker at an
        // equal/lower generation.
        //
        // This set mirrors `ACCEPT_OPERATION_SQL`: `Succeeded`, `Rejected`,
        // `Cancelled`, `Stale`, and `Conflict` are final for that statement,
        // while `Failed` is deliberately retryable except when the failure is
        // `NODE_REMOVED`. A retry of `Failed/INTENT_PERSISTENCE_FAILED` must
        // persist the intent it previously failed to write; treating it as a
        // no-op would let the retry be re-accepted with no durable intent or
        // migration-blocking marker. Keep the two predicates in lockstep.
        if let Some(owner) = input.snapshot_operation_id.as_deref() {
            let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT status, error_code, correlation_id FROM operations WHERE operation_id = ?1",
            )
            .bind(owner)
            .fetch_optional(&mut *conn)
            .await?;
            if let Some((status, error_code, correlation_id)) = row {
                let not_retryable = matches!(
                    status.as_str(),
                    "Succeeded" | "Rejected" | "Cancelled" | "Stale" | "Conflict"
                ) || (status == "Failed"
                    && error_code.as_deref() == Some("NODE_REMOVED"));
                if not_retryable {
                    return Ok(false);
                }
                // #993 follow-up: bind the marker name to the operation's own
                // recorded name in this same write transaction. Two concurrent
                // NULL-correlation replays can both pass the service guard;
                // only one wins the NULL-only backfill, and the loser's UPDATE
                // affects zero rows without error. Without this check both
                // would write their own name through the same-owner arm,
                // leaving `operations.correlation_id` and the marker's
                // `snapshot_name` divergent, so the correlation-derived
                // terminal clear could never match. A NULL correlation keeps
                // the legacy backfill (nothing recorded yet to bind against).
                if let Some(correlation_id) = correlation_id.as_deref() {
                    let recorded = snapshot_name_from_correlation(Some(correlation_id));
                    let requested = input.snapshot_name.as_deref();
                    if recorded != requested {
                        return Err(StoreError::SnapshotNameMismatch {
                            volume_id: input.volume_id.to_string(),
                            operation_id: owner.to_string(),
                            recorded: recorded.unwrap_or(correlation_id).to_string(),
                            requested: requested.unwrap_or("").to_string(),
                        });
                    }
                }
            }
        }

        // #996: only one live snapshot-family owner per volume. Last-writer
        // wins on a single owner column still lets owner B's terminal clear
        // remove the marker while owner A is live, so a second accept is
        // refused at accept time instead. A legacy NULL owner is not this
        // operation and is likewise refused (it is retained for operator
        // repair rather than silently re-owned).
        let marker: Option<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT snapshot_op, snapshot_operation_id \
             FROM volume_desired_state WHERE volume_id = ?1",
        )
        .bind(input.volume_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        if let Some((snapshot_op, existing_owner)) = marker {
            if snapshot_op.is_some() {
                let same_owner = matches!(
                    (existing_owner.as_deref(), input.snapshot_operation_id.as_deref()),
                    (Some(existing), Some(incoming)) if existing == incoming
                );
                if !same_owner {
                    return Err(StoreError::Conflict {
                        entity: "volume",
                        id: input.volume_id.to_string(),
                        reason: "a snapshot-family operation is already in flight for this volume"
                            .into(),
                    });
                }
            }
        }

        let result = sqlx::query(PATCH_VOLUME_SNAPSHOT_SQL)
            .bind(input.volume_id.as_str())
            .bind(generation)
            .bind(&input.desired_status)
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(&input.snapshot_op)
            .bind(&input.snapshot_name)
            .bind(&input.snapshot_operation_id)
            .bind(input.requested_unix_ms)
            .execute(&mut *conn)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
                    StoreError::NotFound {
                        entity: "volume",
                        id: input.volume_id.to_string(),
                    }
                }
                _ => StoreError::from(e),
            })?;
        if result.rows_affected() == 0 {
            // #522 (review S1): a 'Deleting' tombstone blocks the
            // conflict arm (see the SQL) — refuse loudly instead of
            // reporting a stale generation. This must run on `conn` (the
            // same connection that holds the adopted write transaction):
            // the pool-level helper would acquire a *second* connection
            // while the first still holds the write lock: that costs a
            // connection per in-flight adopted mutation (the shipped
            // configs allow four, so concurrent mutations can stall waiting
            // for one), and on SQLite's shared-cache in-memory test
            // database the second connection's read blocks on the held
            // write lock. Running it here needs no extra connection and
            // observes exactly the row state the patch saw.
            return Self::refuse_volume_patch_if_deleting_on(conn, &input.volume_id, generation)
                .await
                .map(|()| true);
        }
        Ok(true)
    }

    /// Read a volume's `volumes`-table summary (node, size, class). Used by
    /// the clone path to materialize the target volume row with the
    /// source's shape (#380: the clone intent used to PATCH a
    /// `volume_desired_state` row for a target volume that nothing ever
    /// created — the FK violation surfaced as a bare
    /// `volume with id {target} not found`).
    pub async fn get_volume_summary(
        &self,
        volume_id: &ResourceId,
    ) -> Result<Option<VolumeSummaryRow>, StoreError> {
        let row = sqlx::query_as::<_, VolumeSummaryRow>(GET_VOLUME_SUMMARY_SQL)
            .bind(volume_id.as_str())
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    /// Read a volume's durable attachment state (#1203).
    ///
    /// Returns `None` when no `volume_desired_state` row exists. A present
    /// row reports the attachment pointer, the owning attachment operation
    /// marker, and the durable online attachment identity (NULL for
    /// legacy/offline attachments and detached rows).
    pub async fn get_volume_attachment_state(
        &self,
        volume_id: &ResourceId,
    ) -> Result<Option<VolumeAttachmentStateRow>, StoreError> {
        let row = sqlx::query_as::<_, VolumeAttachmentStateRow>(
            "SELECT attached_vm_id, attachment_operation_id, attachment_id \
             FROM volume_desired_state WHERE volume_id = $1",
        )
        .bind(volume_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Materialize a clone's target volume row and its desired-state
    /// intent row in ONE `BEGIN IMMEDIATE` transaction (#384).
    ///
    /// This closes the clone path's check-then-upsert TOCTOU and its
    /// source-read/write skew in one place:
    ///
    /// - the source row is read INSIDE the write transaction, so a
    ///   resize of the source committing between the lifecycle's
    ///   pre-check read and this call cannot shape the target from a
    ///   stale capacity (the read and the target write serialize under
    ///   the same RESERVED lock — the resize executor's
    ///   `UPDATE volumes SET capacity_bytes` is the only unguarded
    ///   direct writer this closes);
    /// - the target insert is STRICT (`ON CONFLICT DO NOTHING` +
    ///   rows_affected), so a concurrent same-target materialization
    ///   fails closed with [`StoreError::Conflict`] instead of
    ///   last-writer-wins overwriting the winner's shape;
    /// - an idempotent replay of the same `meta.operation_id`
    ///   (`own_replay = true`) whose conflicting row is exactly the
    ///   shape this operation materialized earlier AND whose VDS
    ///   `clone_operation_id` names this operation is an idempotent
    ///   success (`created = false`, nothing written) — anything else
    ///   that collides is a racing different request (or another
    ///   operation's later incarnation of the same target) and fails
    ///   closed.
    ///
    /// The general [`Self::upsert_volume`] path (agent fragment
    /// reconcile) is deliberately untouched: clone is the only writer
    /// that must not see a pre-existing target row.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present and this call actually materializes the target, the inserts
    /// and the enqueue share the transaction, so the evidence commits with
    /// the clone target. A no-op replay (`own_replay` with a matching row)
    /// writes nothing and therefore enqueues nothing; the caller must let
    /// the direct path record that request.
    pub async fn materialize_clone_target(
        &self,
        source_volume_id: &ResourceId,
        spec: &CloneTargetSpec,
        own_replay: bool,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<CloneTargetMaterialization, StoreError> {
        // BEGIN IMMEDIATE: acquire SQLite's RESERVED lock at transaction
        // start, serializing concurrent writers from the get-go (repo
        // standard for check-then-write pairs — the BFF's VM-create quota
        // transaction and network delete use the same shape). Without
        // IMMEDIATE, two racing clones could both pass the strict insert
        // inside their DEFERRED transactions and deadlock/overwrite.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let generation = generation_to_i64(spec.desired_generation)?;

        // Source read under the write lock: the shape below is the
        // source's committed state as of this transaction, not as of the
        // lifecycle's earlier pre-check read.
        let source = sqlx::query_as::<_, VolumeSummaryRow>(GET_VOLUME_SUMMARY_SQL)
            .bind(source_volume_id.as_str())
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| StoreError::NotFound {
                entity: "volume",
                id: source_volume_id.to_string(),
            })?;

        let insert = sqlx::query(INSERT_VOLUME_FOR_CLONE_SQL)
            .bind(spec.target_volume_id.as_str())
            .bind(spec.placement_node_id.as_ref().map(NodeId::as_str))
            .bind(&spec.display_name)
            .bind(source.capacity_bytes)
            .bind(&source.volume_kind)
            .bind(&source.storage_class)
            .bind(&source.owner_id)
            .bind(spec.requested_unix_ms)
            .bind(&source.image_type)
            .bind(source.migratable)
            .bind(&source.export_ref)
            .bind(source.max_bytes_per_sec)
            .bind(source.max_iops)
            .bind(source.max_bytes_burst)
            .bind(source.max_iops_burst)
            .execute(&mut *tx)
            .await?;

        if insert.rows_affected() == 0 {
            // The target row exists. Two ways to get here:
            //
            // 1. a racing different request materialized it first —
            //    fail closed with Conflict (the request was well-formed
            //    and the target genuinely existed at persist time);
            // 2. THIS operation already materialized it on an earlier
            //    attempt (an idempotent replay of meta.operation_id) —
            //    accept it, but only if the existing row matches this
            //    operation's shape on the fields compared below
            //    (placement node, capacity, kind, storage class, owner);
            //    display_name is deliberately excluded — a cloned row
            //    always carries the target id as its name, so it cannot
            //    distinguish this operation's write from a foreign one.
            //    Anything else is a foreign row that happens to sit on
            //    the target id and must fail closed too.
            if own_replay {
                let existing = sqlx::query_as::<_, VolumeSummaryRow>(GET_VOLUME_SUMMARY_SQL)
                    .bind(spec.target_volume_id.as_str())
                    .fetch_optional(&mut *tx)
                    .await?;
                let matches = existing.is_some_and(|row| {
                    row.node_id.as_deref() == spec.placement_node_id.as_ref().map(NodeId::as_str)
                        && row.capacity_bytes == source.capacity_bytes
                        && row.volume_kind == source.volume_kind
                        && row.storage_class == source.storage_class
                        && row.owner_id == source.owner_id
                        && row.image_type == source.image_type
                        && row.migratable == source.migratable
                        && row.export_ref == source.export_ref
                        && row.max_bytes_per_sec == source.max_bytes_per_sec
                        && row.max_iops == source.max_iops
                        && row.max_bytes_burst == source.max_bytes_burst
                        && row.max_iops_burst == source.max_iops_burst
                });
                if matches {
                    // #979: shape equality is not ownership. Another
                    // operation can materialize the same source -> target
                    // at the same generation after this operation's target
                    // was refused and discarded, so the VDS row must name
                    // THIS operation. A NULL owner (a pre-0091 row) is
                    // deliberately not adoptable.
                    let owner: Option<String> = sqlx::query_scalar(
                        "SELECT clone_operation_id FROM volume_desired_state \
                         WHERE volume_id = ?",
                    )
                    .bind(spec.target_volume_id.as_str())
                    .fetch_optional(&mut *tx)
                    .await?
                    .flatten();
                    if owner.as_deref() == Some(spec.operation_id.as_str()) {
                        return Ok(CloneTargetMaterialization {
                            source,
                            created: false,
                        });
                    }
                    return Err(StoreError::Conflict {
                        entity: "volume",
                        id: spec.target_volume_id.to_string(),
                        reason: "target volume id is not owned by this operation".into(),
                    });
                }
            }
            return Err(StoreError::Conflict {
                entity: "volume",
                id: spec.target_volume_id.to_string(),
                reason: "target volume id already materialized by a concurrent request".into(),
            });
        }

        // The desired-state intent row, generation-guarded, in the same
        // transaction — same shape as `upsert_volume`'s second statement.
        // A stale generation rolls the physical insert back with it.
        let result = sqlx::query(UPSERT_VOLUME_DESIRED_STATE_SQL)
            .bind(spec.target_volume_id.as_str())
            .bind(generation)
            .bind(None::<String>) // desired_status
            .bind(&spec.requested_by)
            .bind(None::<String>) // updated_by
            .bind(None::<&str>) // attached_vm_id
            .bind(None::<String>) // attachment_mode
            .bind(None::<String>) // device_name
            .bind(false) // read_only
            .bind(None::<i64>) // resize_to_bytes
            .bind(source_volume_id.as_str()) // clone_source_volume_id
            .bind(spec.requested_unix_ms)
            .execute(&mut *tx)
            .await?;

        if result.rows_affected() == 0 {
            return Err(StoreError::StaleGeneration {
                entity: "volume",
                id: spec.target_volume_id.to_string(),
                incoming: generation,
            });
        }

        // #979: stamp the creating operation on the target intent. This is
        // a targeted UPDATE rather than another bind on the shared
        // `UPSERT_VOLUME_DESIRED_STATE_SQL`: the fragment-reconcile path
        // must not clear (or claim) clone ownership.
        sqlx::query("UPDATE volume_desired_state SET clone_operation_id = ?2 WHERE volume_id = ?1")
            .bind(spec.target_volume_id.as_str())
            .bind(spec.operation_id.as_str())
            .execute(&mut *tx)
            .await?;

        // #706: enqueue is the last fallible statement, so `Ok` from this
        // call means the clone target and its evidence committed together.
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }

        tx.commit().await?;
        Ok(CloneTargetMaterialization {
            source,
            created: true,
        })
    }

    /// #499 (the #522 review-S1 disambiguation, network-shaped): the
    /// conflict arms of [`UPSERT_NETWORK_DESIRED_STATE_SQL`] (the agent
    /// fragment path — the only production caller of the physical
    /// `networks` upsert) and [`PATCH_NETWORK_STATUS_SQL`] (the
    /// start/stop/restart mutation verbs) refuse to journal over a
    /// `'Deleting'` tombstone at the SQL level; this helper turns that
    /// block into a loud [`StoreError::Conflict`] (gRPC ALREADY_EXISTS
    /// / HTTP 409 through the BFF's `map_ack`, the #384 precedent)
    /// instead of the pre-existing stale-generation refusal. The
    /// network generations the control plane mints are small integers
    /// (BFF create writes 1, update bumps +1) while the mutation verbs
    /// carry wall-clock milliseconds, so the generation guard alone
    /// never blocks a late writer against a tombstone — and, unlike
    /// the volume case, the delete is BFF-direct with NO agent
    /// dispatch, so nothing but this term stands between a late
    /// fragment and a resurrected network.
    ///
    /// Takes an executor (not `&self.pool`) because the two fragment
    /// upserts are still inside their transaction when they disambiguate
    /// — a pool query there would wait on the connection the tx itself
    /// holds (deadlock on a single-connection pool). The tx-bound read
    /// sees the same committed tombstone the refused upsert just
    /// evaluated.
    async fn refuse_network_write_if_deleting<'e, E>(
        executor: E,
        network_id: &ResourceId,
        generation: i64,
    ) -> Result<(), StoreError>
    where
        E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
    {
        let status: Option<Option<String>> = sqlx::query_scalar(
            "SELECT desired_status FROM network_desired_state WHERE network_id = $1",
        )
        .bind(network_id.as_str())
        .fetch_optional(executor)
        .await?;
        if matches!(&status, Some(Some(status)) if status == "Deleting") {
            return Err(StoreError::Conflict {
                entity: "network",
                id: network_id.to_string(),
                reason: "network is deleting; the write was refused (the network stays deleted)"
                    .into(),
            });
        }
        Err(StoreError::StaleGeneration {
            entity: "network",
            id: network_id.to_string(),
            incoming: generation,
        })
    }

    pub async fn upsert_network(&self, input: &NetworkDesiredStateInput) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let generation = generation_to_i64(input.desired_generation)?;

        sqlx::query(UPSERT_NETWORK_SQL)
            .bind(input.network_id.as_str())
            .bind(input.node_id.as_ref().map(NodeId::as_str))
            .bind(&input.display_name)
            .bind(&input.network_class)
            .bind(input.l2.vlan_id)
            .bind(input.l2.uplink_iface.as_deref())
            .bind(input.l2.l2_segment_id.as_deref())
            .bind(input.l2.mtu)
            .bind(input.l2.dhcp_mode.as_deref())
            .bind(input.l2.migratable.map(|v| if v { 1i64 } else { 0i64 }))
            .bind(input.l2.untagged.map(|v| if v { 1i64 } else { 0i64 }))
            .bind(input.l2.role.as_deref())
            .bind(input.requested_unix_ms)
            .execute(&mut *tx)
            .await?;

        let result = sqlx::query(UPSERT_NETWORK_DESIRED_STATE_SQL)
            .bind(input.network_id.as_str())
            .bind(generation)
            .bind(&input.desired_status)
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(&input.firewall_rules_json)
            .bind(&input.nat_rules_json)
            .bind(&input.dhcp_scope_json)
            .bind(
                input
                    .dns_enabled
                    .map(|v| if v { 1 } else { 0 })
                    .unwrap_or(0),
            )
            .bind(&input.dns_scope_json)
            .bind(input.requested_unix_ms)
            .execute(&mut *tx)
            .await?;

        if result.rows_affected() == 0 {
            // #499: a 'Deleting' tombstone blocks the conflict arm (see
            // the SQL) — refuse loudly instead of reporting a stale
            // generation. The whole transaction (the physical `networks`
            // re-assert included) rolls back with this error.
            return Self::refuse_network_write_if_deleting(&mut *tx, &input.network_id, generation)
                .await;
        }

        tx.commit().await?;
        Ok(())
    }

    /// Persist a network desired-state fragment plus its exposure rows.
    ///
    /// `audit` follows [`Self::upsert_vm`]: when present the row is
    /// enqueued inside the desired-state transaction, so a blocked
    /// tombstone or a stale generation commits neither the fragment,
    /// the exposures, nor the evidence.
    pub async fn upsert_network_with_exposures(
        &self,
        input: &NetworkDesiredStateInput,
        exposures: &[NetworkExposureInput],
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let generation = generation_to_i64(input.desired_generation)?;

        sqlx::query(UPSERT_NETWORK_SQL)
            .bind(input.network_id.as_str())
            .bind(input.node_id.as_ref().map(NodeId::as_str))
            .bind(&input.display_name)
            .bind(&input.network_class)
            .bind(input.l2.vlan_id)
            .bind(input.l2.uplink_iface.as_deref())
            .bind(input.l2.l2_segment_id.as_deref())
            .bind(input.l2.mtu)
            .bind(input.l2.dhcp_mode.as_deref())
            .bind(input.l2.migratable.map(|v| if v { 1i64 } else { 0i64 }))
            .bind(input.l2.untagged.map(|v| if v { 1i64 } else { 0i64 }))
            .bind(input.l2.role.as_deref())
            .bind(input.requested_unix_ms)
            .execute(&mut *tx)
            .await?;

        let result = sqlx::query(UPSERT_NETWORK_DESIRED_STATE_SQL)
            .bind(input.network_id.as_str())
            .bind(generation)
            .bind(&input.desired_status)
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(&input.firewall_rules_json)
            .bind(&input.nat_rules_json)
            .bind(&input.dhcp_scope_json)
            .bind(
                input
                    .dns_enabled
                    .map(|v| if v { 1 } else { 0 })
                    .unwrap_or(0),
            )
            .bind(&input.dns_scope_json)
            .bind(input.requested_unix_ms)
            .execute(&mut *tx)
            .await?;

        if result.rows_affected() == 0 {
            // #499: a 'Deleting' tombstone blocks the conflict arm (see
            // the SQL) — refuse loudly instead of reporting a stale
            // generation. The whole transaction (the physical `networks`
            // re-assert and every exposure row included) rolls back with
            // this error: a late agent fragment for a deleted network is
            // dropped, never resurrecting anything.
            return Self::refuse_network_write_if_deleting(&mut *tx, &input.network_id, generation)
                .await;
        }

        for exposure in exposures {
            sqlx::query(crate::network_exposures::UPSERT_SQL)
                .bind(exposure.network_id.as_str())
                .bind(&exposure.service_name)
                .bind(&exposure.protocol)
                .bind(&exposure.listen_address)
                .bind(exposure.listen_port)
                .bind(&exposure.target_address)
                .bind(exposure.target_port)
                .bind(&exposure.exposure_policy)
                .bind(exposure.updated_unix_ms)
                .execute(&mut *tx)
                .await
                .map_err(|e| match &e {
                    sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
                        StoreError::NotFound {
                            entity: "network",
                            id: exposure.network_id.to_string(),
                        }
                    }
                    _ => StoreError::from(e),
                })?;
        }

        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Persist a network status intent fragment.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the intent patch and the outbox enqueue share one
    /// `BEGIN IMMEDIATE` transaction, so the evidence commits with the
    /// network status change or not at all. Every other caller passes
    /// `None` and keeps the original autocommit statement byte-for-byte.
    pub async fn set_network_status(
        &self,
        input: &NetworkStatusPatchInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                Self::set_network_status_on(&mut conn, input).await
            }
            Some(audit) => {
                let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
                Self::set_network_status_on(&mut tx, input).await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    async fn set_network_status_on(
        conn: &mut sqlx::SqliteConnection,
        input: &NetworkStatusPatchInput,
    ) -> Result<(), StoreError> {
        let generation = generation_to_i64(input.desired_generation)?;
        let result = sqlx::query(PATCH_NETWORK_STATUS_SQL)
            .bind(input.network_id.as_str())
            .bind(generation)
            .bind(&input.desired_status)
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(input.requested_unix_ms)
            .execute(&mut *conn)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
                    StoreError::NotFound {
                        entity: "network",
                        id: input.network_id.to_string(),
                    }
                }
                _ => StoreError::from(e),
            })?;
        if result.rows_affected() == 0 {
            // #499 (the #522 review-S1 sibling-verb guard): a 'Deleting'
            // tombstone blocks the conflict arm (see the SQL) — refuse
            // loudly instead of reporting a stale generation.
            return Self::refuse_network_write_if_deleting(conn, &input.network_id, generation)
                .await;
        }
        Ok(())
    }

    /// Read one durable desired network attachment row (`vm_nic_desired_state`).
    pub async fn get_vm_nic(
        &self,
        vm_id: &ResourceId,
        nic_id: &str,
    ) -> Result<Option<VmNicDesiredStateRow>, StoreError> {
        let row = sqlx::query_as::<_, VmNicDesiredStateRow>(
            r#"
            SELECT nic_id, vm_id, network_id, mac_address, ip_address, nic_model
            FROM vm_nic_desired_state
            WHERE vm_id = ? AND nic_id = ?
            "#,
        )
        .bind(vm_id.as_str())
        .bind(nic_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Read every desired network attachment row for a VM ordered by id.
    pub async fn list_vm_nics(
        &self,
        vm_id: &ResourceId,
    ) -> Result<Vec<VmNicDesiredStateRow>, StoreError> {
        let rows = sqlx::query_as::<_, VmNicDesiredStateRow>(
            r#"
            SELECT nic_id, vm_id, network_id, mac_address, ip_address, nic_model
            FROM vm_nic_desired_state
            WHERE vm_id = ?
            ORDER BY nic_id
            "#,
        )
        .bind(vm_id.as_str())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Persist one desired network attachment row. The write always runs in a
    /// `BEGIN IMMEDIATE` transaction so sibling MAC/same-network-IP uniqueness
    /// validation is serialized with the row upsert (and the database's
    /// unique indexes are the final guard); `audit` additionally couples the
    /// outbox enqueue with the NIC write in that same transaction.
    pub async fn upsert_vm_nic(
        &self,
        row: &VmNicDesiredStateRow,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        upsert_vm_nic_on(&mut tx, row).await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Delete one desired network attachment row (detach). `audit` follows
    /// [`Self::upsert_vm_nic`].
    pub async fn delete_vm_nic(
        &self,
        vm_id: &ResourceId,
        nic_id: &str,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<bool, StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                delete_vm_nic_on(&mut conn, vm_id, nic_id).await
            }
            Some(audit) => {
                let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
                let deleted = delete_vm_nic_on(&mut tx, vm_id, nic_id).await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(deleted)
            }
        }
    }

    /// Read one durable desired ISO media attachment row
    /// (`vm_media_desired_state`).
    pub async fn get_vm_media(
        &self,
        vm_id: &ResourceId,
        attachment_id: &str,
    ) -> Result<Option<VmMediaDesiredStateRow>, StoreError> {
        let row = sqlx::query_as::<_, VmMediaDesiredStateRow>(
            r#"
            SELECT vm_id, attachment_id, source_path, desired_status
            FROM vm_media_desired_state
            WHERE vm_id = ? AND attachment_id = ?
            "#,
        )
        .bind(vm_id.as_str())
        .bind(attachment_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Read every desired ISO media attachment row for a VM ordered by id.
    pub async fn list_vm_media(
        &self,
        vm_id: &ResourceId,
    ) -> Result<Vec<VmMediaDesiredStateRow>, StoreError> {
        let rows = sqlx::query_as::<_, VmMediaDesiredStateRow>(
            r#"
            SELECT vm_id, attachment_id, source_path, desired_status
            FROM vm_media_desired_state
            WHERE vm_id = ?
            ORDER BY attachment_id
            "#,
        )
        .bind(vm_id.as_str())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Persist one desired ISO media attachment row. `audit` couples the
    /// outbox enqueue with the media write in one `BEGIN IMMEDIATE`
    /// transaction.
    pub async fn upsert_vm_media(
        &self,
        row: &VmMediaDesiredStateRow,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        sqlx::query(
            r#"
            INSERT INTO vm_media_desired_state (
                vm_id, attachment_id, source_path, desired_status,
                created_at, updated_at
            )
            VALUES (
                ?, ?, ?, ?,
                strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                strftime('%Y-%m-%dT%H:%M:%SZ','now')
            )
            ON CONFLICT (vm_id, attachment_id) DO UPDATE SET
                source_path = EXCLUDED.source_path,
                desired_status = EXCLUDED.desired_status,
                updated_at = EXCLUDED.updated_at
            "#,
        )
        .bind(&row.vm_id)
        .bind(&row.attachment_id)
        .bind(&row.source_path)
        .bind(&row.desired_status)
        .execute(&mut *tx)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
                StoreError::NotFound {
                    entity: "vm",
                    id: row.vm_id.clone(),
                }
            }
            _ => StoreError::from(e),
        })?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Delete one desired ISO media attachment row (detach). Never touches
    /// any host file. `audit` follows [`Self::upsert_vm_media`].
    pub async fn delete_vm_media(
        &self,
        vm_id: &ResourceId,
        attachment_id: &str,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<bool, StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                delete_vm_media_on(&mut conn, vm_id, attachment_id).await
            }
            Some(audit) => {
                let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
                let deleted = delete_vm_media_on(&mut tx, vm_id, attachment_id).await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(deleted)
            }
        }
    }

    /// Read the durable firmware boot-order hint (`vm_desired_state.boot_order_json`).
    /// NULL means no explicit hint; a stored JSON array is returned verbatim.
    pub async fn get_vm_boot_order(
        &self,
        vm_id: &ResourceId,
    ) -> Result<Option<Vec<String>>, StoreError> {
        let raw: Option<Option<String>> =
            sqlx::query_scalar("SELECT boot_order_json FROM vm_desired_state WHERE vm_id = ?")
                .bind(vm_id.as_str())
                .fetch_optional(&self.pool)
                .await?;
        match raw.flatten() {
            None => Ok(None),
            Some(text) => serde_json::from_str::<Vec<String>>(&text)
                .map(Some)
                .map_err(|error| StoreError::InvalidConfiguration {
                    reason: format!(
                        "stored vm_desired_state.boot_order_json is malformed: {error}"
                    ),
                }),
        }
    }

    /// Persist the firmware boot-order hint without touching any other
    /// `vm_desired_state` column. An empty list stores `[]` (clearing the hint).
    /// `audit` couples the outbox enqueue with the boot-order write.
    pub async fn set_vm_boot_order(
        &self,
        vm_id: &ResourceId,
        ordered_attachment_ids: &[String],
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        let encoded = serde_json::to_string(ordered_attachment_ids).map_err(|error| {
            StoreError::InvalidConfiguration {
                reason: format!("invalid boot_order: {error}"),
            }
        })?;
        if encoded.len() > 65536 {
            return Err(StoreError::InvalidConfiguration {
                reason: "invalid boot_order: encoded list exceeds 65536 bytes".to_string(),
            });
        }
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                let result =
                    sqlx::query("UPDATE vm_desired_state SET boot_order_json = ? WHERE vm_id = ?")
                        .bind(&encoded)
                        .bind(vm_id.as_str())
                        .execute(&mut *conn)
                        .await?;
                if result.rows_affected() == 0 {
                    return Err(StoreError::NotFound {
                        entity: "vm_desired_state",
                        id: vm_id.to_string(),
                    });
                }
                Ok(())
            }
            Some(audit) => {
                let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
                let result =
                    sqlx::query("UPDATE vm_desired_state SET boot_order_json = ? WHERE vm_id = ?")
                        .bind(&encoded)
                        .bind(vm_id.as_str())
                        .execute(&mut *tx)
                        .await?;
                if result.rows_affected() == 0 {
                    return Err(StoreError::NotFound {
                        entity: "vm_desired_state",
                        id: vm_id.to_string(),
                    });
                }
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }
}

/// One durable desired ISO media attachment (`vm_media_desired_state`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct VmMediaDesiredStateRow {
    pub vm_id: String,
    pub attachment_id: String,
    pub source_path: String,
    pub desired_status: String,
}

async fn delete_vm_media_on(
    conn: &mut sqlx::SqliteConnection,
    vm_id: &ResourceId,
    attachment_id: &str,
) -> Result<bool, StoreError> {
    let result =
        sqlx::query("DELETE FROM vm_media_desired_state WHERE vm_id = ? AND attachment_id = ?")
            .bind(vm_id.as_str())
            .bind(attachment_id)
            .execute(&mut *conn)
            .await?;
    Ok(result.rows_affected() > 0)
}

/// One durable desired network attachment (`vm_nic_desired_state`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct VmNicDesiredStateRow {
    pub nic_id: String,
    pub vm_id: String,
    pub network_id: String,
    pub mac_address: Option<String>,
    pub ip_address: Option<String>,
    pub nic_model: String,
}

async fn upsert_vm_nic_on(
    conn: &mut sqlx::SqliteConnection,
    row: &VmNicDesiredStateRow,
) -> Result<(), StoreError> {
    let existing_owner: Option<String> =
        sqlx::query_scalar("SELECT vm_id FROM vm_nic_desired_state WHERE nic_id = ?")
            .bind(&row.nic_id)
            .fetch_optional(&mut *conn)
            .await?;
    if existing_owner
        .as_deref()
        .is_some_and(|owner| owner != row.vm_id)
    {
        return Err(StoreError::Conflict {
            entity: "vm_nic",
            id: row.nic_id.clone(),
            reason: format!(
                "network attachment id already belongs to vm {}",
                existing_owner.as_deref().unwrap_or("")
            ),
        });
    }
    // Serialized sibling validation: the surrounding `BEGIN IMMEDIATE`
    // transaction guarantees the check and write are atomic against
    // concurrent attach/replace admissions. The attachment being written is
    // excluded so same-attachment replay and same-MAC/IP replacement remain
    // valid.
    if let Some(mac) = row
        .mac_address
        .as_deref()
        .map(str::trim)
        .filter(|mac| !mac.is_empty())
    {
        let conflict: Option<String> = sqlx::query_scalar(
            r#"
            SELECT nic_id FROM vm_nic_desired_state
            WHERE vm_id = ?
              AND nic_id != ?
              AND mac_address IS NOT NULL
              AND trim(mac_address) != ''
              AND lower(trim(mac_address)) = lower(?)
            LIMIT 1
            "#,
        )
        .bind(&row.vm_id)
        .bind(&row.nic_id)
        .bind(mac)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(other_nic) = conflict {
            return Err(StoreError::Conflict {
                entity: "vm_nic",
                id: row.nic_id.clone(),
                reason: format!(
                    "MAC address {mac} is already used by network attachment '{other_nic}' on vm {}",
                    row.vm_id
                ),
            });
        }
    }
    if let Some(ip) = row
        .ip_address
        .as_deref()
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
    {
        let conflict: Option<String> = sqlx::query_scalar(
            r#"
            SELECT nic_id FROM vm_nic_desired_state
            WHERE vm_id = ?
              AND nic_id != ?
              AND network_id = ?
              AND ip_address IS NOT NULL
              AND trim(ip_address) != ''
              AND trim(ip_address) = ?
            LIMIT 1
            "#,
        )
        .bind(&row.vm_id)
        .bind(&row.nic_id)
        .bind(&row.network_id)
        .bind(ip)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(other_nic) = conflict {
            return Err(StoreError::Conflict {
                entity: "vm_nic",
                id: row.nic_id.clone(),
                reason: format!(
                    "IP address {ip} on network {} is already used by network attachment '{other_nic}' on vm {}",
                    row.network_id, row.vm_id
                ),
            });
        }
    }
    sqlx::query(
        r#"
        INSERT INTO vm_nic_desired_state (
            nic_id, vm_id, network_id, mac_address, ip_address, nic_model,
            created_at, updated_at
        )
        VALUES (
            ?, ?, ?, ?, ?, ?,
            strftime('%Y-%m-%dT%H:%M:%SZ','now'),
            strftime('%Y-%m-%dT%H:%M:%SZ','now')
        )
        ON CONFLICT (nic_id) DO UPDATE SET
            vm_id = EXCLUDED.vm_id,
            network_id = EXCLUDED.network_id,
            mac_address = EXCLUDED.mac_address,
            ip_address = EXCLUDED.ip_address,
            nic_model = EXCLUDED.nic_model,
            updated_at = EXCLUDED.updated_at
        "#,
    )
    .bind(&row.nic_id)
    .bind(&row.vm_id)
    .bind(&row.network_id)
    .bind(&row.mac_address)
    .bind(&row.ip_address)
    .bind(&row.nic_model)
    .execute(&mut *conn)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
            StoreError::NotFound {
                entity: "vm_or_network",
                id: format!("{}:{}", row.vm_id, row.network_id),
            }
        }
        sqlx::Error::Database(db_err) if db_err.is_unique_violation() => {
            let message = db_err.message().to_ascii_lowercase();
            let reason = if message.contains("mac") {
                format!(
                    "MAC address {} is already used by another network attachment on vm {}",
                    row.mac_address.as_deref().unwrap_or("").trim(),
                    row.vm_id
                )
            } else if message.contains("ip") || message.contains("network") {
                format!(
                    "IP address {} on network {} is already used by another network attachment on vm {}",
                    row.ip_address.as_deref().unwrap_or("").trim(),
                    row.network_id,
                    row.vm_id
                )
            } else {
                "duplicate network attachment addressing on vm".to_string()
            };
            StoreError::Conflict {
                entity: "vm_nic",
                id: row.nic_id.clone(),
                reason,
            }
        }
        _ => StoreError::from(e),
    })?;
    Ok(())
}

async fn delete_vm_nic_on(
    conn: &mut sqlx::SqliteConnection,
    vm_id: &ResourceId,
    nic_id: &str,
) -> Result<bool, StoreError> {
    let result = sqlx::query("DELETE FROM vm_nic_desired_state WHERE vm_id = ? AND nic_id = ?")
        .bind(vm_id.as_str())
        .bind(nic_id)
        .execute(&mut *conn)
        .await?;
    Ok(result.rows_affected() > 0)
}

#[derive(Clone)]
pub struct VmDesiredStateInput {
    pub vm_id: ResourceId,
    pub node_id: Option<NodeId>,
    pub display_name: String,
    pub tenant_id: Option<String>,
    pub placement_policy: Option<String>,
    pub desired_generation: Generation,
    pub desired_status: Option<String>,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub target_node_id: Option<NodeId>,
    pub cpu_count: Option<i32>,
    pub memory_bytes: Option<i64>,
    pub image_ref: Option<String>,
    pub boot_mode: Option<String>,
    pub desired_power_state: Option<String>,
    /// G5 vsock device opt-in. `None` means "not specified": a fresh
    /// insert defaults to 0 (off), and an update preserves the stored
    /// value (the COALESCE in the upsert) so callers that do not carry
    /// the field cannot silently strip a VM's device intent.
    pub vsock_enabled: Option<bool>,
    /// #1254: opt-in virtio-balloon configuration. `None` preserves an
    /// existing row (and leaves a fresh row completely NULL = no device);
    /// `Some` writes the coherent enabled/size/feature tuple.
    pub balloon: Option<chv_common::balloon::BalloonConfig>,
    /// #1250: server-assigned stable SMBIOS platform UUID. `None` preserves
    /// an existing persisted value and leaves a new row NULL for
    /// [`DesiredStateRepository::ensure_vm_platform_uuid`] to fill at dispatch.
    pub platform_uuid: Option<String>,
    /// #1253 / ADR-022 explicit v1 boot identity. `None` leaves existing v1
    /// columns untouched (legacy rows stay NULL and dispatch compatibly).
    pub boot: Option<VmBootDesiredState>,
    /// #1213: optional firmware boot-order hint (ordered storage/media
    /// attachment ids). `None` preserves an existing row on upsert; an empty
    /// vector explicitly clears the hint.
    pub boot_order: Option<Vec<String>>,
    pub requested_unix_ms: i64,
}

/// Normalized durable v1 boot identity persisted on `vm_desired_state`.
///
/// Only content identity and the direct-kernel command line are stored; no
/// node-local artifact paths ever cross the control-plane store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VmBootDesiredState {
    pub contract_version: i64,
    pub mode: VmBootDesiredStateMode,
    pub ref_digest: String,
    /// Full v1 firmware artifact metadata for firmware boot; direct-kernel
    /// boot carries only the content-addressed boot-set digest above.
    pub ref_size_bytes: Option<u64>,
    pub ref_media_type: Option<String>,
    pub ref_architecture: Option<String>,
    pub cmdline: Option<String>,
    pub kernel_release: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmBootDesiredStateMode {
    Firmware,
    DirectKernel,
}

impl VmBootDesiredStateMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Firmware => "firmware",
            Self::DirectKernel => "direct_kernel",
        }
    }
}

#[derive(Clone)]
pub struct VmPowerStatePatchInput {
    pub vm_id: ResourceId,
    pub desired_generation: Generation,
    pub desired_status: Option<String>,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub target_node_id: Option<NodeId>,
    pub desired_power_state: Option<String>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct VmMetadataPatchInput {
    pub vm_id: ResourceId,
    pub display_name: Option<String>,
    /// `None` = unchanged; `Some(None)` = clear; `Some(Some(_))` = replace.
    pub description: Option<Option<String>>,
    /// `None` = unchanged; `Some(map)` = replace (including empty to clear).
    pub labels: Option<std::collections::BTreeMap<String, String>>,
    pub desired_generation: Generation,
    pub requested_by: Option<String>,
    pub target_node_id: Option<NodeId>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct VmResourcesPatchInput {
    pub vm_id: ResourceId,
    pub cpu_count: Option<i32>,
    pub memory_bytes: Option<i64>,
    pub desired_generation: Generation,
    pub requested_by: Option<String>,
    pub target_node_id: Option<NodeId>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct VmBalloonTargetPatchInput {
    pub vm_id: ResourceId,
    pub balloon_size_bytes: u64,
    pub desired_generation: Generation,
    pub requested_by: Option<String>,
    pub target_node_id: Option<NodeId>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct VolumeDesiredStateInput {
    pub volume_id: ResourceId,
    pub node_id: Option<NodeId>,
    pub display_name: String,
    pub capacity_bytes: i64,
    pub volume_kind: Option<String>,
    pub storage_class: Option<String>,
    /// Ownership for a NEW volumes row (clone materialization copies the
    /// source's owner). NULL on conflict preserves the existing owner.
    pub owner_id: Option<String>,
    /// `raw`/`qcow2` (ADR-031 §3). `None` on conflict preserves the
    /// stored format; a NEW row defaults to `raw`.
    pub image_type: Option<String>,
    /// Whether the volume is promised shareable across hosts. `None` on
    /// conflict preserves the stored value; a NEW row defaults to false
    /// (the API defaults new volumes to true instead).
    pub migratable: Option<bool>,
    /// E07 portable export id. `None` on conflict preserves the stored
    /// linkage; a NEW row stays NULL (legacy dispatch).
    pub export_ref: Option<String>,
    /// #1258: durable per-volume disk QoS. `None` on conflict preserves the
    /// stored values (and a NEW row leaves QoS unconfigured). The BFF's
    /// explicit update_qos mutation clears or replaces them directly.
    pub max_bytes_per_sec: Option<i64>,
    pub max_iops: Option<i64>,
    pub max_bytes_burst: Option<i64>,
    pub max_iops_burst: Option<i64>,
    pub desired_generation: Generation,
    pub desired_status: Option<String>,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub attached_vm_id: Option<ResourceId>,
    pub attachment_mode: Option<String>,
    pub device_name: Option<String>,
    pub read_only: bool,
    pub resize_to_bytes: Option<i64>,
    pub snapshot_op: Option<String>,
    pub snapshot_name: Option<String>,
    pub clone_source_volume_id: Option<ResourceId>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct VolumeAttachmentPatchInput {
    pub volume_id: ResourceId,
    pub desired_generation: Generation,
    pub desired_status: Option<String>,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub attached_vm_id: Option<ResourceId>,
    /// #1081: the `operations.operation_id` whose attachment intent this
    /// patch writes. It commits in the same statement as `attached_vm_id`,
    /// so a Failed row can later prove its intent landed even though
    /// resize/snapshot advance the shared desired generation. `None` is for
    /// direct/non-lifecycle writes and clears prior evidence.
    pub attachment_operation_id: Option<String>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct VolumeResizePatchInput {
    pub volume_id: ResourceId,
    pub desired_generation: Generation,
    pub desired_status: Option<String>,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub resize_to_bytes: Option<i64>,
    /// Row 16: the `operations.operation_id` owning this resize marker.
    /// `None` is the historical legacy path.
    pub resize_operation_id: Option<String>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct VolumeSnapshotPatchInput {
    pub volume_id: ResourceId,
    pub desired_generation: Generation,
    pub desired_status: Option<String>,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub snapshot_op: Option<String>,
    pub snapshot_name: Option<String>,
    /// The `operations.operation_id` that owns this marker (#993/#996).
    ///
    /// The terminal clear CASes on this identity, not on the mutable
    /// `desired_generation`, so a sibling attach/resize generation bump (or
    /// a stale replay of an older accept) cannot strand or steal the marker.
    /// `None`/legacy rows are never cleared by an operation.
    pub snapshot_operation_id: Option<String>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct NetworkDesiredStateInput {
    pub network_id: ResourceId,
    pub node_id: Option<NodeId>,
    pub display_name: String,
    pub network_class: Option<String>,
    /// E03 access-mode L2 identity (ADR-032). Defaults preserve the historical
    /// untagged, MTU-1500, CHV-DHCP, tenant-role behavior for every
    /// pre-E03 caller.
    pub l2: NetworkL2Input,
    pub desired_generation: Generation,
    pub desired_status: Option<String>,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub firewall_rules_json: Option<String>,
    pub nat_rules_json: Option<String>,
    pub dhcp_scope_json: Option<String>,
    pub dns_enabled: Option<bool>,
    pub dns_scope_json: Option<String>,
    pub requested_unix_ms: i64,
}

/// The additive access-mode VLAN columns on `networks` (ADR-032 §6).
///
/// Every field is optional so an absent value means "leave the stored/default
/// value alone"; the API layer fills the complete set when it creates a
/// network. `vlan_id = None` is the untagged (historical) path.
#[derive(Clone, Default)]
pub struct NetworkL2Input {
    pub vlan_id: Option<u32>,
    pub uplink_iface: Option<String>,
    pub l2_segment_id: Option<String>,
    pub mtu: Option<u32>,
    pub dhcp_mode: Option<String>,
    pub migratable: Option<bool>,
    pub untagged: Option<bool>,
    pub role: Option<String>,
}

#[derive(Clone)]
pub struct NetworkStatusPatchInput {
    pub network_id: ResourceId,
    pub desired_generation: Generation,
    pub desired_status: Option<String>,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub requested_unix_ms: i64,
}

fn generation_to_i64(generation: Generation) -> Result<i64, StoreError> {
    i64::try_from(generation.get()).map_err(|source| StoreError::InvalidConfiguration {
        reason: format!("generation out of range for bigint column: {source}"),
    })
}
