# CHV Cluster API v1
**Status:** Proposed — 2026-12-08
**Consumers:** `chv-controlplane-service`, `chv-controlplane-store`, `chv-webui-bff`, `chvctl`, `chv-agent` (enrollment/inventory client), operator automation, qualification scripts
**Authority:** ADR-030 (cluster topology and control-plane availability, availability amended by ADR-051), with transport owned by ADR-029, single-active-writer posture owned by ADR-011 as amended by ADR-051, and node-state vocabulary already implemented in `crates/chv-controlplane-types/src/domain.rs`

## 1. Purpose and scope

This contract defines the **logical** cluster and node API: enrollment,
inventory, endpoint advertisement, health, drain, maintenance, removal, and
placement. It is the surface `chvctl`, the WebUI (through the BFF), and
qualification scripts program against.

In scope:

- the cluster resource and its status/health projection;
- the node resource, its lifecycle states, and its advertised endpoint;
- enrollment, rotation, revocation, and removal;
- drain, maintenance, scheduling pause/resume, and explicit placement;
- generation fencing for node and placement mutations.

Out of scope, owned elsewhere:

- **Transport crypto and listener posture.** ADR-029 owns mTLS, certificate
  content, the `9443/tcp` agent listener, endpoint authority, and
  `deployment.topology` enforcement. This contract owns only the signature of
  the logical operations and must not restate or weaken ADR-029.
- Storage owner selection (`chv-volume-backend-v1`), the NFS class
  (`chv-cluster-storage-profile-v1`), network fields
  (`chv-network-model-v1`), version refusal
  (`chv-cluster-compatibility-matrix-v1`), and the superseded HA-lite restart
  policy (`chv-ha-policy-v1`, historical only; ADR-051/E14 owns control-plane
  replication).
- Automatic control-plane HA/failover, leader election, or active-active/
  multi-writer SQLite. ADR-011 as amended by ADR-051 keeps one active control
  plane; active-passive replication and fenced promotion are owned by
  [`chv-control-plane-replication-v1`](chv-control-plane-replication-v1.md),
  including `GET /v1/control-plane/sync` and peer role/status fields.

## 2. Normative terms

The key words **MUST**, **MUST NOT**, **SHOULD**, and **MAY** are normative.

| Term | Meaning |
|---|---|
| Cluster | One active control plane (plus an optional passive, non-serving replication peer) and every enrolled node it manages. `cluster_id` is stable for the control plane's lifetime. |
| Node | An enrolled `chv-agent` host. A node is not present in the cluster until enrollment succeeds. |
| Lifecycle state | The durable `NodeState` value. Reuses the implemented vocabulary: `Discovered`, `Bootstrapping`, `HostReady`, `StorageReady`, `NetworkReady`, `TenantReady`, `Degraded`, `Draining`, `Maintenance`, `Failed`, `Unreachable`. |
| Schedulable | `NodeState::TenantReady` and not scheduling-paused. Nothing else is schedulable. |
| Health | A freshness-bounded observation (`Unknown`, `Healthy`, `Degraded`, `Unreachable`). Health is not lifecycle state. |
| Endpoint generation | `agent_endpoint_generation`: monotonic counter bumped on re-enrollment, address change, or certificate rotation (ADR-029 §4). |
| Placement generation | The VM's durable placement counter, bumped on every placement commit. |

A node that reports `Degraded` or `Unreachable` MUST NOT be treated as
schedulable because its last inventory advertised free capacity.

## 3. Wire/API shape

### 3.1 Surfaces

| Surface | Transport | Owner |
|---|---|---|
| Operator API | HTTP/JSON under `/v1/cluster/**`, `/v1/nodes/**`, `/v1/vms` placement fields | CP/BFF |
| CP → agent dispatch | gRPC `proto/controlplane/control-plane-node.proto` | existing generated stubs |
| Agent → CP report | gRPC `EnrollmentService`, `InventoryService`, `TelemetryService` | existing generated stubs |

The protobuf files are the source of truth for field names and types; **the
generated code owns field numbering**. This contract names fields, never tag
numbers. New fields are additive per ADR-014 and `buf breaking`.

### 3.2 Cluster resource

```json
{"cluster_id":"cl-...","display_name":"string",
 "control_plane":{"version":"x.y.z","topology":"single-host|multi-host",
   "cp_instance_id":"uuid","cp_boot_id":"uuid","cluster_epoch":41},
 "node_count":3,"schedulable_node_count":2,
 "lifecycle":"Forming|Ready|Degraded|QuorumLost","generation":41,
 "observed_at":"2026-12-08T10:00:00Z"}
```

`cp_instance_id` is the stable, operator-trusted control-plane identity.
`cp_boot_id` is diagnostic only. `cluster_epoch` increments on a promoted
restore (`chv-controlplane adopt --new-instance`); an agent accepts a higher
epoch for the same `cluster_id` and **fails closed on equal epoch with a
different `cp_instance_id`** (ADR-030 §2, D-CL5). The BFF exposes these as
read-only; they are not operator-settable.

`GET /v1/cluster` returns this; `GET /v1/cluster/health` returns the health
projection (§3.7). The BFF's `ListNodes`/`GetNode`/`ListClusters` project it.

### 3.3 Node resource

| Field | Type | Notes |
|---|---|---|
| `node_id` | string | Immutable after enrollment; also the TLS identity (ADR-029). |
| `hostname`, `display_name` | string | Observed vs operator-editable; neither is identity. |
| `advertise_addr` | string \| null | Learned from inventory; MUST be unicast, non-loopback, non-link-local (ADR-029 §4). |
| `agent_grpc_port` / `agent_grpc_server_name` | u16 / string | Port defaults to `9443`; server name is `node_id`, never operator-set. |
| `agent_endpoint_generation` | u64 | Bumped on re-enroll/address change/rotation. |
| `agent_transport` | `unix` \| `tcp` | Persisted; `unix` for same-host installs. |
| `lifecycle_state` | enum | §2 vocabulary. |
| `schedulable` | bool | Derived: `TenantReady` ∧ ¬paused ∧ ¬drained ∧ heartbeat ≤ 15 s ∧ inventory ≤ 45 s ∧ derived health `Healthy` (D-CL3, §8.4). |
| `health` | enum | `Unknown` default; never rendered healthy without a fresh observation. |
| `labels` | map | Scheduling and anti-affinity selectors. |
| `inventory` | object | `cpu_threads`, `memory_bytes`, `storage_classes`, `network_capabilities`, `hypervisor_capabilities`, `authority_mode`. |
| `hugepage_inventory` | object \| null | Additive slice-2 readback of persisted host hugepage facts: `status`, `default_page_size_bytes`, `probed_unix_ms`, derived freshness, `detail`, and `pools` (size bytes, total/free/reserved/surplus pages). JSON `null` when absent or withdrawn; non-OK probes are rendered verbatim and never fabricated. |
| `certificate_serial` | string | Denylist key (ADR-029 §3). |
| `last_seen_at` | timestamp | Freshness source. |
| `removed_at` | timestamp \| null | Tombstone marker. |

The node vocabulary is not extended by this contract: `is_schedulable()` is
load-bearing across the orchestrator, the reaper, and the BFF.

### 3.4 Enrollment and identity operations

| Operation | Shape | Semantics |
|---|---|---|
| `POST /v1/cluster/nodes/enroll` | `EnrollmentRequest{bootstrap_token, inventory, versions}` | Single-use bootstrap token presented over mTLS with a bootstrap-class certificate. Returns `node_id`, `node-client` and `node-server` material, and the node CA. |
| `GET /v1/nodes/enrollment-capabilities` | — | Viewer-tier BFF JSON read. Reports whether online enrollment is available, its reason when unavailable, topology, TTL/use bounds, control-plane URL, and CP server CA SHA-256 fingerprint. Never returns secret material. |
| `GET /v1/nodes/enrollment-invitations` | `?limit=` | Viewer-tier BFF JSON read of non-secret invitation rows (status, bindings, timestamps, actor). |
| `GET /v1/nodes/enrollment-invitations/{invitation_id}` | — | Viewer-tier BFF JSON read of one invitation; `404 NODE_ENROLLMENT_INVITATION_NOT_FOUND` when absent. Never returns the bundle, token, or private key. |
| `POST /v1/nodes/enrollment-invitations` | `{node_id, display_name?, expected_advertise_addr, expires_in_seconds?}` | Admin-only BFF JSON mutation (also requires `must_change_password=false` and CSRF-safe JSON). Mints a pending node-bound invitation plus a bootstrap-class certificate (clientAuth only) and returns the one-time `join_bundle` with `bundle_filename` exactly once. The bundle is never persisted or logged in plaintext. |
| `POST /v1/nodes/enrollment-invitations/cancel` | `{invitation_id, reason?}` | Admin-only BFF JSON mutation. Synchronously cancels the invitation, revokes its token, and retires its bootstrap certificate serial. Refuses consumed invitations with `NODE_ENROLLMENT_ALREADY_CONSUMED`. |
| `POST /v1/nodes/join-tokens` | `{label, intended_node_id?, ttl_seconds?, max_uses?}` | Admin-only BFF JSON mutation. Returns the one-time `chv_jtok_…` token, prompt-only one-liner, expiry/use bounds, and is also exposed as `chvctl node join-token create`. |
| `GET /v1/nodes/join-tokens` | — | Admin-only BFF JSON read of non-secret join-token metadata (never token material). |
| `POST /v1/nodes/join-tokens/revoke` | `{token_id, reason?}` | Admin-only BFF JSON mutation; revokes future joins only, leaving already-enrolled nodes unaffected. |
| `JoinNode` (gRPC `EnrollmentService`) | `JoinNodeRequest{join_token, node_id, advertise_addr, inventory, versions, client_csr_pem, server_csr_pem, migration_tls?}` | Token-only CSR enrollment over a TLS channel pinned to the CP server CA (no client certificate required). Verifies CP TLS/SAN/EKU, consumes the join token transactionally, rejects existing/tombstoned identities, signs CSRs into managed class certificates, issues the per-node credential once, and returns no private keys. |
| `GetEnrollmentTrust` (gRPC `EnrollmentService`) | `EnrollmentTrustRequest{}` | Public first-contact trust discovery returning only the three public CA PEMs (`cp_server_ca_pem`, `cp_client_ca_pem`, `node_ca_pem`); no secrets. |
| `POST /v1/nodes/{id}/rotate-certificate` | `RotateNodeCertificateRequest` | Managed-class certificates only; issues both identities, bumps `agent_endpoint_generation`, evicts the pooled client. |
| `POST /v1/nodes/{id}/revoke-certificate` | `{serial, reason}` | Adds the serial to `node_certificate_revocations`; a revoked serial cannot re-enroll without a new invitation or join token. |
| `DELETE /v1/nodes/{id}` | `{allow_workload_stop: bool, reason}` | Removes the node from placement, fails every queued operation it owns with `NODE_REMOVED`, and tombstones the identity. Refuses (`NODE_REMOVAL_UNSAFE`) while any non-stop operation it owns is still `Running`, because that work may already be on the wire. With running VMs it stops them only when `allow_workload_stop=true` and tombstones only after `Stopped` is observed. Every unreachable node is refused until a confirmed hard power-off/fence exists (D-CL5; no BMC-based automatic VM restart is proposed after ADR-051 superseded ADR-034); certificate revocation is never the fence. Volume-lease release is E07's addition. Idempotent; a replay returns the recorded removal operation. |

**Replay decision (fail-closed).** Enrollment is **not** idempotent on token
replay. A bootstrap token, invitation token, or join token that has already
been consumed or revoked is refused before any node, certificate, credential,
or token state is written. For `EnrollNode`, a replay of a consumed token is
refused (`ENROLLMENT_TOKEN_INVALID`; `ENROLLMENT_TOKEN_REUSED` where a legacy
same-node replay is detected) and leaves the existing node untouched. For
`JoinNode`, every reject path returns the non-enumerating
`ENROLLMENT_TOKEN_INVALID` before token consumption, CSR signing, or issuance.
A fresh token/invitation is required to retry a failed or completed enrollment;
re-enrollment is an explicit new workflow and never reuses a tombstoned node id
(`NODE_ENROLLMENT_TOMBSTONED`). Concurrent `JoinNode` attempts consume at most
`max_uses` in the transactional commit.

Refusal codes include `ENROLLMENT_TOKEN_INVALID`, `ENROLLMENT_TOKEN_REUSED`,
`ENROLLMENT_TOKEN_NODE_MISMATCH`, `ENROLLMENT_CERT_CLASS_INVALID`,
`ENROLLMENT_BOOTSTRAP_CERT_RETIRED`, `NODE_ENROLLMENT_ADVERTISE_MISMATCH`,
`NODE_ENROLLMENT_ADVERTISE_ADDR_REQUIRED`,
`NODE_ENROLLMENT_ADVERTISE_ADDR_INVALID`, `NODE_ENROLLMENT_NODE_EXISTS`,
`NODE_ENROLLMENT_TOMBSTONED`, `NODE_ENROLLMENT_UNAVAILABLE`,
`NODE_ENROLLMENT_CREDENTIALS_UNAVAILABLE`, `NODE_ENROLLMENT_TTL_INVALID`,
`NODE_ENROLLMENT_PENDING_LIMIT`, `NODE_ENROLLMENT_PENDING_EXISTS`,
`NODE_ENROLLMENT_ALREADY_CONSUMED`, `NODE_ENROLLMENT_INVITATION_NOT_FOUND`,
`NODE_ENROLLMENT_ID_INVALID`, `NODE_ENROLLMENT_RATE_LIMITED`,
`ENROLLMENT_RATE_LIMITED`, `PASSWORD_CHANGE_REQUIRED`, and `CSRF_REJECTED`.
Expected advertise addresses must be canonical unicast IP literals and are
verified before token consumption or certificate issuance; a mismatch leaves
the invitation pending. Invitation and join-token mutations are rate-limited
per actor (30/min) and enrollment attempts per source IP (60/min).

**Certificate classes and legacy gate.** Node leaves carry an explicit
organizational-unit marker: `chv-cert-class=managed` for steady-state/rotation
identities and `chv-cert-class=bootstrap` (short-lived, clientAuth only) for
enrollment. Bootstrap-class leaves are accepted only by `EnrollNode`; managed
certificates are accepted by steady-state, rotation, and report paths.
Unmarked legacy certificates remain accepted only while the explicit
compatibility gate is open (`CHV_STRICT_NODE_CERT_CLASS` unset/false); setting
it closes the window. Newly joined nodes do not write or materialize
`/etc/chv/jwt.secret`, and their serial console is explicitly disabled until
per-node console trust is implemented (ADR-029 §6.1).

Removal is not a certificate operation. Revoking the certificate does not stop
vCPUs or release a volume lease, so it MUST NOT be used as the removal fence.
If no confirmed stop and no confirmed hard power-off are available, removal is
refused with `NODE_REMOVAL_UNSAFE` (ADR-030 §7, D-CL3).

### 3.5 Lifecycle operations

| Operation | Request | Notes |
|---|---|---|
| `POST /v1/nodes/{id}/drain` | `{allow_workload_stop: bool, timeout_seconds?: u32}` | Moves `TenantReady` → `Draining`; blocks new placement immediately. With live migration available, evacuates migratable VMs; otherwise blocks on local-storage VMs unless `allow_workload_stop`. |
| `POST /v1/nodes/{id}/maintenance` | `{reason}` | `Draining` or `Degraded` → `Maintenance`. Requires the node to be empty of running VMs, or `force` with an audit reason. |
| `POST /v1/nodes/{id}/exit-maintenance` | `{}` | Returns to `TenantReady` only after health and inventory are fresh again. |
| `POST /v1/nodes/{id}/pause-scheduling` | `{}` | Sets a scheduling pause without changing lifecycle state. |
| `POST /v1/nodes/{id}/resume-scheduling` | `{}` | Clears the pause; refuses if lifecycle is not schedulable. |

Drain MUST be level-triggered and resumable: a CP restart during a drain
re-derives progress from durable state.

### 3.5.1 VM resize (`POST /v1/vms/resize`)

The body names the dimensions to change; at least one is required:

```json
{"vm_id":"vm-a","cpu_count":4}
{"vm_id":"vm-a","memory_bytes":4294967296}
{"vm_id":"vm-a","cpu_count":4,"memory_bytes":4294967296}
```

`memory_mb` is accepted as a bytes-multiplier alias (same overflow guard as
create). An omitted dimension is **left unchanged**: the handler resolves it
from the VM's current `vm_desired_state` row inside the same `BEGIN IMMEDIATE`
transaction that reads the quota delta, so a partial resize needs no
client-side read-modify-write and cannot race another writer. A body with
neither dimension is `BAD_REQUEST` ("at least one of cpu_count or
memory_bytes is required"). The args-hashed idempotency key and the quota
delta are derived from the resolved pair — an omitted dimension contributes a
zero delta, never a fabricated `0` — and the response `summary` names only
the dimensions the resize actually changes.

### 3.5.2 VM metadata (`POST /v1/vms/metadata`)

Operator/admin, VM-owner-gated metadata mutation for display name, description,
labels, and the coherent hugepage policy pair:

```json
{"vm_id":"vm-a","name":"web-frontend","description":"public web","labels":{"env":"prod"}}
{"vm_id":"vm-a","hypervisor_overrides":{"memory_hugepages":true,"memory_hugepage_size_bytes":2097152}}
```

At least one of `name`, `description`, `labels`, or `hypervisor_overrides` is
required. `name` (`display_name` is accepted as an alias and must agree when
both are present) uses the bounded display-name vocabulary; `description` is
bounded and `null` or `""` clears it; `labels` is a bounded string map and
`null` clears it to `{}`; optional `expected_generation` is a positive
compare-and-swap fence. `hypervisor_overrides` accepts only
`memory_hugepages` (boolean) and `memory_hugepage_size_bytes` (supported
`2097152`/`1073741824` bytes) with tri-state update decoding: omitted preserves
the persisted value, an integer replaces it, explicit JSON `null` clears the
size, and setting `memory_hugepages=false` clears the size in the same update.
An explicit size requires effective `memory_hugepages=true` (per-VM override
else global `hypervisor_settings.memory_hugepages`), and `memory_bytes` must be
a positive exact multiple of the size; other tuning fields remain immutable.
Validation runs before desired-state mutation. This route is mounted by both
the BFF router and the authoritative CP admin router, with the same tri-state
and validation behavior. A hugepage pair update on a VM that is not non-live
`Created`/`Stopped`/`Failed`, or that has an in-flight
lifecycle/migration/restore/snapshot operation, refuses typed
`HUGE_PAGE_UPDATE_REQUIRES_STOPPED` (HTTP 409) before mutation; in-flight
blocking excludes every terminal operation status (including `Rejected` and
`Conflict`) and every terminal migration phase (including `NeedsAttention`)
derived from the shared vocabularies, while unknown values remain fail-closed.
When the final effective policy enables hugepages (including a metadata-only
update inheriting the global `hypervisor_settings.memory_hugepages=true`
default), the owning node must advertise the `hugepage-accounting` token;
absence—including after capability withdrawal—refuses `FEATURE_UNAVAILABLE`
(HTTP 501, terminal for the operation, node remains schedulable for other
work) before desired-state mutation, generation bump, or journaling. Clearing
hugepages to `false` in the same update needs no token. Malformed payloads and
unknown/raw hypervisor overrides are rejected before journaling.
Accepted requests answer `{accepted, task_id, vm_id, summary,
next_refresh_path}` and journal `UpdateVmMetadata` with an idempotency key
derived from the canonical payload (including the raw `hypervisor_overrides`
patch); an identical replay of a live/succeeded operation returns the recorded
operation with `recorded_status`, while a retry after a terminal failure
retires the key with `:superseded:<operation_id>` and mints a fresh operation
(disclosed as `retried_after`) instead of replaying `accepted: true`.
On core-managed nodes CP dispatches the update through generation ≥ 2 desired
state so Core derives and executes `UpdateVm` without touching a live VMM;
metadata-only updates do not touch the VMM, config file, or power state, while
a coherent hugepage policy pair update rewrites verified next-boot config only
for a non-live VM with no live VMM. `POST /v1/vms` accepts `filters.label`
(`key` or `key=value`) and matches labels in `filters.query`; list/detail
responses include additive `description`, `labels`, and `hugepage_policy`
fields. `hugepage_policy` reports persisted `memory_hugepages`/size, effective
boolean, explicit effective size (never a fabricated host-default size), and
`effective_hugepage_size_source` (`explicit`/`host_default`/null). On create,
absent/null `hypervisor_overrides.memory_hugepage_size_bytes` is unset and an
integer sets the size (coalescing explicit `memory_hugepages=true`); the same
boundary validation and `FEATURE_UNAVAILABLE` token check run before any
desired-state or journal write.

### 3.5.3 Clone-target reclaim (`POST /v1/volumes/reclaim-clone-target`)

Admin-only audited repair for a retained clone target whose `CloneVolume`
operation terminally failed after a re-dispatch (#990):

```json
{"volume_id":"vol-target","confirm":true}
```

`volume_id` is required and `confirm` MUST be `true`; a missing/false
`confirm` is `BAD_REQUEST` and reaches no store mutation. The handler loads the
target's node, backend class, and carrier locator, then asks that node's agent
for a read-only artifact probe (see the volume-backend contract, §4.7.1). The
probe performs no lease/session acquisition and writes no cache or generation
observation.

- `exists = true` or `part_in_flight = true` → `409 Conflict` (`CONFLICT`);
  nothing is removed.
- a non-local `backend_class` (for example `nfs`) → `409 Conflict`
  (`CONFLICT`): its carrier path is not recorded on the retained row without a
  session, so this repair cannot prove absence and refuses.
- probe transport failure → `503 NODE_UNAVAILABLE` (`NODE_UNAVAILABLE`); the
  request is retryable and nothing is removed.
- a clean probe → one `BEGIN IMMEDIATE` store transaction re-checks the
  #979/#990 guard set (terminal `Failed` operation with `dispatch_attempts >=
  2`, matching clone source and the retaining operation's acceptance
  generation, no observed state, no live dependent, no other non-terminal
  operation on the target), deletes the target `volumes` +
  `volume_desired_state` rows, and inserts a `ReclaimCloneTarget` audit
  operation (`Succeeded`, `correlation_id = "reclaim_of=<clone_operation_id>"`)
  atomically.

The response reports `node_id`, `backend_class`, `locator`, the probe facts
(`exists`, `part_in_flight`, `size_bytes`), `removed_rows`, and
`reclaim_operation_id`. A replay after the target is gone is an idempotent
refusal, not a second audit row.

The probe is point-in-time: a retry that starts **after** it can still publish
into the freed id. `confirm` records the operator's consent; it is not proof
that no copy is in flight. The operator must stop or remove any replayable
operation and make the node quiescent before reclaiming.

### 3.5.4 Online disk and NIC operations (ADR-053; O2a volume resize, O2b disk attach, and O2c live NIC attach default-off)

[ADR-053](../adr/053-online-volume-and-network-attachment.md) defines the
contract for three running-VM operations without shutdown or restart: growing
an attached volume, attaching an additional disk, and attaching a new network
device. O2a implements the online volume-resize carrier/stord/runtime path,
O2b implements the online disk-attach carrier/stord/runtime path, and O2c
implements live NIC attach on a distinct Core/runtime path, each behind a
default-false internal gate. The agent does not advertise the
`online-volume-resize`, `online-volume-attach`, or `online-nic-attach` tokens;
CP/BFF admission requires exact `core-managed` authority and the owning node's
exact durable `ServiceVersions.feature_capabilities` report (reusing additive
CP migration `0107_node_feature_capabilities.sql`; no new Core/CP migration;
absent/empty/stale/malformed reports and legacy/NULL/unknown/`core-native`
authority fail closed `FEATURE_UNAVAILABLE`/typed validation before journaling,
and dispatch rechecks withdrawal), no new native API route, no UI/CLI control,
no live-KVM or guest-network qualification, and no token advertisement; default
online requests are refused and current stopped/offline behavior and canonical
requests/digests are unchanged.

Target admission and response rules:

- **Explicit online intent.** Running-VM resize/disk attach/NIC attach requires
  explicit additive online intent (`ResizeVolumeRequest.online` +
  `attachment_id`, `AttachVolumeRequest.online` + `attachment_id`, stord
  `OpenVolumeRequest.attachment_id`, `AttachNetworkRequest.online`); stopped/
  offline requests with absent/default fields keep their existing canonical
  bytes and behavior, and malformed/partial/unknown online fields fail closed.
  The CP/BFF refuses an online request before journaling when the node lacks
  the corresponding token (`online-volume-resize`, `online-volume-attach`,
  `online-nic-attach`; for O2a/O2b/O2c this means the owning node's exact
  durable capability report, absent/empty/stale/malformed failing closed) or
  when authority is legacy/NULL/unknown/`core-native`, or when the target is
  not strictly `Running`, or when durable attachment/ownership/class/format/
  generation evidence is missing or contradictory. Online disk attach also
  requires local raw `data`, clean detached ownership, no active lease/copy/
  migration conflict, and a safe exact `attachment_id` never derived from
  `volume_id`. Online NIC attach also requires an access-mode network, explicit
  safe `attachment_id` distinct from the network ref, derived
  `<vm_id>-<network_ref>` id, and VM id, canonical MAC, complete explicit IPv4
  addressing (`ip_address`, `cidr`, `gateway`), and no missing/duplicate/
  conflicting attachment; BFF strict online ingress refuses malformed/partial/
  unknown/derived/synthesized fields and online detach/replace before mutation,
  while absent/default `online=false` preserves offline B1 behavior.
- **No shutdown or fallback.** An accepted online operation is a Core-journaled
  operation with VM/volume locks and must not stop, restart, recreate, or
  legacy-downgrade the VM. Online disk attach must prove observed VMM device
  presence after `adapter.add_disk`; RPC acceptance alone is ambiguous, and a
  missing/unreachable/non-running VMM under online intent is a typed failure
  with no `vm-config.json` next-boot staging. Proven `AttachDiskNotApplied` may
  unwind the new stord session; any other/ambiguous outcome preserves the
  session for `InspectRequired`, never destructive rollback or blind resend. A
  partial failure (for example storage grown but device resize not applied) is
  reported as a distinct partial/pending state.
- **Truthful success wording.** Success means the host exposed the resource
  and observed the device/attachment; the guest must still rescan/detect the
  disk or NIC, grow filesystems, or configure addressing. API/UI/CLI responses
  must not claim guest utilization, filesystem growth, or NIC-online state from
  host evidence alone.
- **Network scope.** Live NIC scope is add/attach only. Existing
  `DetachNetwork`/`ReplaceNetworkAttachment` remain stopped-only until a
  separate design and qualification and refuse live/online requests. O2c's
  distinct runtime path keeps nwd transactional port/tap/DHCP attach, then
  calls `add_net` for the exact NIC id/tap/MAC on the reachable Running VMM,
  requires observed device presence, and atomically upserts `vm-config.json`
  with metadata sidecar/seed convergence and durable step evidence. Proven
  pre-device failure rolls back only newly created port/tap/DHCP state with
  typed `NetworkAttachmentRollbackFailed` propagation; proven `add-net`
  not-applied rolls back the new port while preserving reused-tap ownership;
  ambiguous/lost-reply preserves the port/device and enters `InspectRequired`;
  post-device/config-write failure preserves the live NIC/port for idempotent
  config convergence; no duplicate `add_net` retry, no stop/restart, and no
  legacy `AddNet`/`add_net` fallback. Old agents/CP peers that ignore online
  intent fail closed on existing stopped/active-session checks; they never
  silently degrade. Host device/port exposure is not guest-networking proof.

### 3.6 Placement

`POST /v1/vms` and template instantiation accept a placement block:

```json
{"node_id":"node-a","placement":{"policy":"explicit|least-allocated",
 "anti_affinity_group":"string|null","expected_placement_generation":7}}
```

Rules:

1. When more than one schedulable node exists, `node_id` is **required**. A
   request without it is `INVALID_ARGUMENT`; there is no "newest node"
   default (D-MH7).
2. With exactly one schedulable node and no `node_id`, the CP MAY place
   implicitly and MUST record the chosen node in the operation journal.
3. `least-allocated` selects the schedulable node with the lowest committed
   vCPU then memory ratio, breaking ties by `node_id` ascending. It MUST NOT
   select a node whose advertised storage classes or network capabilities
   cannot serve the request.
4. `anti_affinity_group` forbids two members of the same group on one node.
   An unsatisfiable group is `PLACEMENT_UNSATISFIABLE` before journaling.
5. A placement mutation carries `expected_placement_generation`. A mismatch
   is `STALE_GENERATION`; the caller re-reads placement and retries with the
   fresh generation, never by forcing.
6. Placement MUST NOT select a node that is `Draining`, `Maintenance`,
   `Degraded`, `Failed`, or `Unreachable`, even if inventory looks free.

VM create's `disk_size_gb` is a capacity request, not a hint: `size_bytes` is
`disk_size_gb × 1024^3` and MUST be at least the selected image's materialized
(raw on-disk or qcow2 virtual) size, so the minimum whole-GiB value is
`ceil(materialized_bytes / 1024^3)`. Only the `1..=65536` GiB range is rejected
synchronously; an undersized value is accepted and then refused by the agent
during dispatch with an in-band `CreateVm` `Failed` / `INVALID_ARGUMENT`. The
VM MUST NOT be advertised as `Running`, and a boot volume that was never
materialized MUST NOT remain attached. The guard applies only while the volume's
artifact does not exist yet; an already-materialized volume is not compared
against the seed.

### 3.7 Status and health endpoints

`GET /v1/cluster/health` returns per-dimension status plus the evidence age:

```json
{"cluster":"Degraded","dimensions":{"control_plane":{"status":"Healthy","age_seconds":0},
 "nodes":{"status":"Degraded","healthy":2,"total":3},
 "storage":{"status":"Unknown","detail":"nfs export health stale"},
 "network":{"status":"Healthy"},"migrations":{"status":"Healthy","in_flight":1}},
 "quorum":{"voters":4,"majority":3,"reachable":3,"status":"Held|Lost|NotApplicable"}}
```

`status` is one of `Healthy`, `Degraded`, `Unknown`, `Unavailable`. Aggregate
`cluster` is the worst dimension; `Unknown` is never promoted to `Healthy`, and
every dimension MUST carry the age of its observation.

## 4. Data model and invariants

1. `nodes` gains `advertise_addr`, `agent_grpc_address`,
   `agent_grpc_server_name`, `agent_endpoint_generation`,
   `agent_transport`, `removed_at` (proposed migration: next free number —
   the transition plan's `0063`/`0064` are already used).
2. `node_desired_state.desired_generation` and
   `node_observed_state.observed_generation` remain the fencing pair; a lower
   ack is ignored. `agent_endpoint_generation` is a third, separate counter
   that fences the **endpoint**, not the desired state. Node-control
   desired-state writes are monotonic (a lower generation is refused) and
   refused for tombstoned nodes; auto-generation node-control reuse reads the
   durable node generation in the same write transaction, reserves and records
   a strictly newer generation when a reused retryable row's recorded
   generation is missing or not newer, and revalidates node liveness before
   reusing a legacy retryable `Failed` row. Node-control failure
   reconciliation is likewise fenced in one store transaction on the node's
   durable liveness: a tombstoned node's retryable rows (including legacy
   `Failed` rows) are terminalized `Failed/NODE_REMOVED` rather than
   `DRAIN_BLOCKED`, and the RPC reports `NODE_NOT_FOUND` (404) even when no
   retryable row is listed.
3. A removed node's row is a tombstone: `removed_at` set, endpoint cleared,
   identity retained for audit. A late inventory report is refused as
   `NODE_NOT_FOUND`, never resurrected.
4. Placement is durable and committed atomically with the operation that
   changes it; a VM MUST NOT have two recorded placements.
5. Inventory is advisory except for advertised storage classes, network
   capabilities, `authority_mode`, and endpoint fields — those are binding.
6. Node health follows D-CL3 on the control-plane receipt clock: heartbeat older
   than 15 s is `Degraded`, older than 30 s is `Unreachable` (strict `>`), and
   an explicit `Unreachable` overlay wins immediately. A missing or
   older-than-45 s inventory report is `Degraded` (capacity evidence cannot be
   trusted). A stale projection MUST never be rendered as `Healthy`.

## 5. Error codes and mapping

| Contract code | Condition | `ChvError` | gRPC | HTTP |
|---|---|---|---|---|
| `NODE_NOT_FOUND` | Unknown or removed node id | `NotFound` | `NOT_FOUND` | 404 |
| `NODE_NOT_SCHEDULABLE` | Node not `TenantReady`, or paused/drained | `Conflict` | `FAILED_PRECONDITION` | 409 |
| `NODE_UNREACHABLE` | Endpoint learned but dial fails / circuit open | `BackendUnavailable` | `UNAVAILABLE` | 503 |
| `NODE_REMOVAL_UNSAFE` | Running VMs remain without a confirmed stop, a non-stop operation is still in flight, or an unreachable node has no confirmed hard power-off | `FailedPrecondition` | `FAILED_PRECONDITION` | 409 |
| `STALE_GENERATION` | Observed generation behind expected | `StaleGeneration` | `FAILED_PRECONDITION` | 409 |
| `QUORUM_LOST` | Membership decision requires D-CL4 quorum and quorum is absent (never a CP replication/promotion quorum) | `Conflict` | `FAILED_PRECONDITION` | 409 |
| `PLACEMENT_UNSATISFIABLE` | No node satisfies explicit/derived constraints | `ResourceExhausted` | `RESOURCE_EXHAUSTED` | 409 |
| `TOPOLOGY_MISMATCH` | Declared `deployment.topology` contradicts configured listeners or the peer's declared topology | `InvalidArgument` | `FAILED_PRECONDITION` | 409 |
| `FEATURE_UNAVAILABLE` | Required feature token (`online-volume-resize`, `online-volume-attach`, `online-nic-attach`, etc.) absent on CP/agent/operator enablement | `Unimplemented` | `UNIMPLEMENTED` | 501 |

Rules:

1. `NODE_UNREACHABLE` is retryable with bounded backoff; the other codes in
   the table are terminal and MUST NOT be retried by a reaper.
   `TOPOLOGY_MISMATCH` MUST be raised at startup where possible and at dispatch
   otherwise; it is never a warning. `FEATURE_UNAVAILABLE` is terminal for the
   operation but is not a node failure; the node remains schedulable for other
   work.

## 6. Idempotency and retries

1. Every mutating call carries an `operation_id` and an `idempotency_key`.
   Replay of an accepted key returns the recorded outcome without a new side
   effect; a different payload under the same key is `CONFLICT`.
2. `enroll`, `drain`, `enter-maintenance`, `exit-maintenance`, `remove`, and
   `revoke-certificate` MUST be idempotent. Removing a removed node succeeds
   with the recorded outcome.
3. Placement mutations are fenced by `expected_placement_generation`, not by
   `operation_id` alone. A retry after a lost reply MUST reuse the original
   `operation_id` and the original expected generation; changing either
   creates a new logical operation.
4. Endpoint changes bump `agent_endpoint_generation`; the client pool is
   keyed by `(node_id, endpoint_generation)` so a rotation never reuses a
   stale channel (ADR-029 I7).
5. A drain is a long-running operation whose progress is durable: a CP restart
   resumes polling, it does not restart evacuation from scratch.
6. Refusals are journaled as terminal outcomes and are replay-visible; they
   MUST NOT be silently converted into retries.

## 7. Compatibility and versioning

1. New request/response fields are additive. Field numbers are never reused
   and removals emit `reserved` (ADR-014).
2. `cluster_id` is a read-only projection in v1; a deployment without it
   reports the control plane's stable installation id rather than minting a
   new cluster on upgrade.
3. `deployment.topology` accepts `single-host` and `multi-host`; a third value
   is a new contract version, not a new enum member. CP/agent skew is governed
   by `chv-cluster-compatibility-matrix-v1`, not by this contract.
4. Unknown enum values from a newer peer MUST degrade to `Unspecified`/
   `unknown` handling, never to the most permissive value.

## 8. Security

1. Transport authentication, node identity, certificate content, and
   revocation are owned by ADR-029; this contract defines no second identity
   mechanism.
2. Enrollment bootstrap tokens are single-use, short-lived, and scoped to one
   intended `node_id` where supplied. A token MUST NOT be reusable after a
   successful enrollment.
3. A node MUST NOT enroll or re-enroll another node's identity. The CP derives
   identity from the certificate, never from a request field.
4. `DELETE /v1/nodes/{id}` and `revoke-certificate` are privileged and MUST be
   audited with actor, reason, and affected serial.
5. `advertise_addr` MUST NOT be accepted from a request body; it is learned
   from the authenticated agent's inventory only.
6. Cluster status endpoints MUST require an authenticated operator session and
   MUST NOT be reachable from a tenant network.

## 9. Observability

Required metrics: `chv_cluster_nodes{state,health}`,
`chv_cluster_schedulable_nodes`, `chv_cluster_node_last_seen_age_seconds{node_id}`,
`chv_cluster_node_present{node_id}`,
`chv_cluster_placement_decisions_total{policy,result}`,
`chv_cluster_placement_refusals_total{code}`, and
`chv_cluster_drain_duration_seconds{result}`.

Required logs: enrollment accepted/refused (token id, never the token),
rotation, revocation, drain start/finish, and each placement decision with
`node_id`, policy, and committed generation. Required audits: enrollment,
rotation, revocation, removal, maintenance entry/exit, and placement override,
following the existing `audit_log`/`audit_outbox` pattern.

## 10. Examples

Enrollment (agent → CP):

```json
{"bootstrap_token":"bst_...","inventory":{"node_id":"","hostname":"hv-02",
 "cpu_threads":64,"memory_bytes":274877906944,"storage_classes":["local","nfs"],
 "network_capabilities":["vlan-access"],"authority_mode":"CORE_MANAGED"},
 "versions":{"chv_agent_version":"0.5.0"}}
```

Drain refusal with a local-storage VM present:

```json
{"code":"NODE_NOT_SCHEDULABLE","message":"node hv-02 holds 2 VMs with
 local-storage volumes; set allow_workload_stop or migrate them first",
 "operation_id":"op-..."}
```

## 11. Open questions

1. Quorum arithmetic for even-sized clusters (2 and 4 nodes) is membership
   quorum only (D-CL4: majority of configured non-removed voters; no odd-count
   requirement); 2-node VM HA-lite was refused historically and the HA-lite
   direction is superseded by ADR-051. Control-plane replication/promotion
   does not use this quorum. This contract only transports `QUORUM_LOST`.
2. Should `least-allocated` consider committed disk on shared classes, or only
   CPU/memory in v1? Disk on NFS is pool-wide.
3. Are labels free-form or validated against a registry? A registry prevents
   typo-driven anti-affinity that silently never matches.
