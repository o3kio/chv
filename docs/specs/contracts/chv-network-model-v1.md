# CHV Network Model v1
**Status:** Proposed — 2026-12-08
**Consumers:** `chv-nwd-core`, `chv-agent-core` (network dispatch), `chv-controlplane-service` (network desired state, migration preflight), `chv-webui-bff`, `chvctl`, `chv-architecture-validate` (design-time checks)
**Authority:** ADR-032 (cluster network VLAN model), extending the network boundary in ADR-021 (overlay is out of scope here) and the datapath ownership in ADR-013

## 1. Purpose and scope

This contract defines the tenant/cluster network object for a 3–5 host
cluster: its fields, its access-mode VLAN invariants, its DHCP/DNS posture, and
the invariants that make a VM migratable.

In scope:

- the network fields and their validation;
- access-mode VLAN realization on an uplink;
- DHCP and DNS ownership (external vs CHV);
- MTU validation;
- migration-related network invariants (identity, tap pre-create, GARP);
- the v1 refusal of trunking, NAT-for-migratable, and IPv6 tenant claims.

Out of scope:

- VXLAN/overlay/VTEP and the stretched-L2 fabric. ADR-021 owns that; v1
  refuses overlay networks for migratable VMs.
- trunked VM NICs and VLAN-aware bridge filtering. Deferred.
- IPv6 tenant addressing. Deferred; v1 makes no IPv6 tenant claim.
- host firewall policy content. The existing firewall-policy dispatch is
  unchanged; this contract only requires that the migration path not depend on
  it.

## 2. Normative terms

The key words **MUST**, **MUST NOT**, **SHOULD**, and **MAY** are normative.

| Term | Meaning |
|---|---|
| Access-mode VLAN | One VLAN per network, realized as a VLAN subinterface on the uplink plus a bridge; the VM tap is untagged on that bridge. |
| Trunk | A VM NIC carrying multiple VLANs (802.1Q tagged). Not supported in v1. |
| Uplink | The physical NIC (or bond) that carries the VLAN subinterface. |
| L2 segment | The physical/logical broadcast domain behind an uplink. Identified by an operator-declared `l2_segment_id`. |
| Network identity | `(network_id, vlan_id, l2_segment_id)`. Two hosts realize the same network only when all three agree. |
| CHV DHCP | `chv-nwd`'s dnsmasq instance. Single-host/lab only. |
| External DHCP | An operator-run DHCP server on the same L2. Required for cluster networks. |

## 3. Wire/API shape

### 3.1 Network object

```json
{
  "network_id": "net-120",
  "name": "prod-app-120",
  "role": "tenant",
  "mode": "access",
  "vlan_id": 120,
  "uplink": "bond0",
  "l2_segment_id": "dc1-rack-a-uplink",
  "bridge": "br-120",
  "ipv4": {
    "cidr": "10.20.120.0/24",
    "gateway": "10.20.120.1"
  },
  "dhcp": {"mode": "external", "range_start": null, "range_end": null},
  "dns": ["10.20.0.53", "10.20.0.54"],
  "mtu": 1500,
  "scope": "fleet|node",
  "migratable": true
}
```

Field rules:

| Field | Rule |
|---|---|
| `name` | Human label; not an identity. |
| `role` | `management` \| `migration` \| `storage` \| `tenant`. A `migration` network MUST be exclusive: no tenant NIC, storage mount, or management listener may share its L2. This is unconditional, not a mode toggle (D-CL7). |
| `vlan_id` | Integer **1–4094** inclusive, or `null` for untagged. `0` and `4095` are reserved and invalid. |
| `mode` | `access` only in v1. `trunk` is a new contract version. |
| `uplink` | Must exist on every node that realizes the network. |
| `l2_segment_id` | Operator-declared; required for `migratable=true`. It is the only way to prove two hosts share an L2. |
| `bridge` | Realized name; may differ per host only if `l2_segment_id`, `vlan_id`, and MTU agree. |
| `ipv4.cidr` | IPv4 CIDR. IPv6 is not a v1 tenant claim. |
| `ipv4.gateway` | Must be inside `cidr` or be `null`. |
| `dhcp.mode` | `external`, `chv`, or `none`. |
| `dns` | IPv4 addresses; empty means "use the DHCP-provided servers". |
| `mtu` | Must equal the uplink MTU end-to-end. |
| `migratable` | When true, the network must satisfy §4.3. |

### 3.2 Dispatch

The CP sends network intent to the agent via `ApplyNetworkDesiredState`
(`proto/controlplane/control-plane-node.proto`). The agent calls
`chv-nwd`'s `EnsureNetworkTopology` with a `TopologySpec`
(`proto/node/chv-nwd-api.proto`), which today carries `network_id`,
`bridge_name`, `subnet_cidr`, `gateway_ip`, `tenant_id`, `vni`, and
`overlay_type`. `vlan_id`, `uplink`, `l2_segment_id`, `mtu`, and `dhcp_mode`
are **additive fields**; the generated code owns numbering.

Tap creation uses `NicSpec { nic_id, vm_id, network_id, mac_address, tap_name,
ip_address }` unchanged. The tap is created on the VLAN bridge and remains
untagged.

### 3.3 Realization on a node

For `vlan_id != null`, nwd MUST:

1. create or reuse `<uplink>.<vlan_id>` as a VLAN subinterface;
2. create or reuse a bridge and enslave the subinterface to it;
3. attach the VM tap to that bridge untagged;
4. leave the uplink itself untagged/unchanged for other VLANs.

If `vlan_id` is null, the tap attaches to the bridge directly.

### 3.4 Live NIC attach (ADR-053; O2c default-off implementation)

[ADR-053](../adr/053-online-volume-and-network-attachment.md) defines the
contract for adding a new NIC to a **running** VM without shutdown or restart.
O2c implements this path only behind a default-false internal CP/BFF gate; no
feature token is advertised today and nested-KVM/guest-network qualification is
pending.

- **Explicit online intent.** Control-plane `AttachNetworkRequest` adds an
  additive `online` flag (field 5). Absent/false preserves the B1 step 1
  stopped-VM path and its existing prove-stopped/teardown semantics and
  canonical request/digest bytes. When `online = true`, CP/BFF admission
  requires the enabled internal gate, exact `core-managed` authority, the
  owning node's exact durable `online-nic-attach` capability report (reusing CP
  migration `0107_node_feature_capabilities.sql`; no new Core/CP migration),
  strict desired+observed `Running`, an access-mode network, canonical safe
  attachment/network/VM ids, a canonical MAC, complete explicit IPv4
  addressing, and an explicit `attachment_id` distinct from the network ref,
  derived `<vm_id>-<network_ref>` id, and VM id, with no missing/duplicate/
  conflicting attachment. BFF strict online ingress requires explicit
  attachment id/network id/canonical MAC/addressing and refuses
  unknown/partial/malformed/derived/synthesized values before mutation. The
  Core/runtime live path is distinct from `apply_stopped_network_mutation` and
  the legacy `AddNet`/`add_net` handler. Old agents ignore the field and their
  stopped-only path must fail closed on a running VM; legacy non-Core attach
  refuses `online=true` in-band; CP capability negotiation refuses before
  dispatch/journal.
- **No live detach/replace claim.** `DetachNetwork` and
  `ReplaceNetworkAttachment` remain stopped-only. Only adding/attaching a new
  NIC is in scope; online detach/replace requests are refused.
- **nwd port transaction and VMM presentation.** The live path keeps nwd's
  per-network serialization, lock ordering, canonical
  `<attachment_id>::<network_ref>` port identity, transactional
  `AttachVmNic` tap/DHCP/policy rollback, and `tap_created` ownership rules.
  After the nwd port succeeds, the Core runtime presents the exact NIC/tap/MAC
  on the reachable running VMM (`add_net`/Cloud Hypervisor `/vm.add-net`) with
  the exact new NIC id and observes the device; it never stops/restarts the
  VM, never duplicates an existing NIC id/MAC or retries a duplicate `add_net`,
  and never falls back to stopped mutation or legacy `add_net`.
- **Config and failure truth.** After device observation the runtime atomically
  upserts the `net` entry in persisted `vm-config.json` (temp write, fsync,
  rename, directory sync, readback verify) with metadata sidecar/seed
  convergence; crash recovery uses durable operation step evidence to complete
  config idempotently without duplicating the device or silently removing a
  live NIC. A proven pre-device failure rolls back only newly created port/tap/
  DHCP state; a proven-not-applied `add-net` rolls back the new port while
  preserving reused-tap ownership (additive nwd
  `DetachVmNicRequest.preserve_tap`); an ambiguous/lost-reply VMM outcome
  preserves the port and enters `InspectRequired`; post-device/config-write
  failure preserves the live NIC/port and surfaces partial/inspect-required for
  idempotent config convergence. Rollback failures remain typed
  `NetworkAttachmentRollbackFailed` preserving original and rollback causes.
  The guest must discover/configure the NIC (DHCP/static); host port/device
  existence is not guest-online proof, and no guest network configuration is
  automated or claimed.

## 4. Data model and invariants

### 4.1 Access-mode invariants

1. One network has at most one `vlan_id`. A network needing two VLANs is two
   networks.
2. The tuple `(node_id, uplink, vlan_id)` MUST be unique. A second network
   claiming the same tuple on the same node is `VLAN_CONFLICT`.
3. No VM NIC is trunked. A VM that needs tagged frames is out of scope.
4. The bridge MUST NOT be shared by two networks with different `vlan_id`.
5. The `vlan_id` on the network object and the realized subinterface MUST
   match. A mismatch is a health failure, not a silent repin.

### 4.2 DHCP and DNS

1. `dhcp.mode = chv` is permitted only when the cluster has exactly one
   schedulable node **and** `migratable=false`. Otherwise it is
   `DHCP_MULTI_HOST_FORBIDDEN`.
2. Two CHV DHCP servers MUST NOT serve the same L2 segment. The CP enforces
   this by refusing a second `chv` scope whose `l2_segment_id` matches an
   existing one.
3. Cluster networks use `dhcp.mode = external` (or `none` with static
   addressing). This is a correctness requirement: duplicate dnsmasq
   instances on one L2 hand out conflicting leases.
4. CHV DNS (`EnsureDnsScope`) has the same single-host restriction.
5. The UI MUST warn, not silently allow, when an operator selects `chv` DHCP
   on a multi-node cluster.

### 4.3 Migration invariants

A network is migratable only when:

1. `mode = access` (no NAT, no overlay, no passthrough);
2. `dhcp.mode` is `external` or `none` — never `chv`;
3. source and destination resolve the same `(vlan_id, l2_segment_id)` and the
   same `mtu`;
4. the destination can pre-create the tap on its bridge **before** cutover;
5. gratuitous ARP is sent for the VM's IPv4/MAC after cutover, through the
   destination agent (`SendGratuitousArp` already exists);
6. the memory stream travels on a `role = migration` network or an
   operator-provided tunnel, and is never combined with tenant or storage
   traffic. A combined segment is refused with `NETWORK_UNSUPPORTED_FOR_MIGRATION`.

NAT is refused for migratable VMs (`NETWORK_UNSUPPORTED_FOR_MIGRATION`). A NAT
network remains usable for non-migratable single-host workloads.

### 4.4 MTU

1. `mtu` is validated against the uplink on every realizing node and against
   the peer hosts' uplinks.
2. Jumbo frames are validated, never assumed.
3. When DHCP is external, MTU is the operator's responsibility; CHV MUST still
   record the intended MTU and refuse a mismatch between hosts. When DHCP is
   `chv`, MTU is advertised as option 26 (`DhcpScope.mtu`).

## 5. Error codes and mapping

| Contract code | Condition | `ChvError` | HTTP |
|---|---|---|---|
| `VLAN_INVALID` | `vlan_id` outside 1–4094, `0`, `4095`, or a non-integer | `InvalidArgument` | 400 |
| `VLAN_CONFLICT` | `(node, uplink, vlan_id)` already owned by another network, or a bridge VLAN mismatch | `Conflict` | 409 |
| `UPLINK_MISSING` | `uplink` absent on a realizing node | `InvalidArgument` | 409 |
| `DHCP_MULTI_HOST_FORBIDDEN` | `chv` DHCP requested on a multi-node cluster or a second scope on one L2 | `Conflict` | 409 |
| `MTU_MISMATCH` | Network MTU differs from the uplink or from a peer host | `Conflict` | 409 |
| `NETWORK_UNSUPPORTED_FOR_MIGRATION` | NAT/overlay/trunk/passthrough or `chv` DHCP on a migratable network | `Unimplemented` | 409 |

Namespace note: `crates/chv-architecture-validate/src/codes.rs` already defines
design-time finding codes (`VLAN_UNAVAILABLE`, `BRIDGE_UNAVAILABLE`,
`DHCP_RANGE_INVALID`, `IP_ALREADY_USED`). Those are **designer/validation
findings**, not runtime API errors. The two vocabularies MUST NOT be merged:
a design warning may exist on a model that has never been deployed, while a
runtime refusal means the live node rejected the intent.

## 6. Idempotency and retries

1. Network create/update carries `operation_id` and
   `desired_generation`. nwd applies an intent only when the generation is
   newer than its last applied generation; an older generation is ignored and
   reported.
2. `EnsureNetworkTopology` is idempotent: re-applying the same intent makes no
   change and returns success.
3. Creating a VLAN subinterface that already exists with the right
   configuration is success, not a conflict. Existing with a **different**
   configuration is `VLAN_CONFLICT`.
4. Deleting a network with taps attached MUST fail unless `force`, and a
   forced delete MUST detach taps first and be audited.
5. Transient network-daemon restarts are retried with bounded backoff; a
   refusal code is never retried.

## 7. Compatibility and versioning

1. Fields are additive; `vlan_id`, `uplink`, `l2_segment_id`, `mtu`, and
   `dhcp_mode` are optional on the wire. An absent `vlan_id` means untagged.
2. `mode = access` is the only v1 value. `trunk` MUST be refused by a v1
   implementation with `Unimplemented`, not silently treated as access.
3. v1 makes **no IPv6 tenant claim**. An IPv6 `cidr` is `InvalidArgument`;
   future IPv6 support is additive (`ipv6` object) and requires no breaking
   change.
4. A `TopologySpec` from an older CP without VLAN fields must keep working as
   an untagged bridge, preserving single-host behaviour.
5. `l2_segment_id` is operator data. Changing it is a network identity change
   and MUST be treated as a new network for migration purposes.
6. Live NIC attach (`AttachNetworkRequest.online`, ADR-053 O2c default-off
   implementation) is additive and default false; absent/false preserves
   stopped-VM behavior and canonical request bytes. The agent does not advertise
   the `online-nic-attach` token; a v1 implementation without the enabled
   internal gate and exact durable owning-node capability report refuses online
   intent (`FEATURE_UNAVAILABLE`) before journaling and never silently treats it
   as a stopped-VM attach. Online detach/replace are not part of v1.

## 8. Security

1. VLAN separation is the tenant isolation boundary on the L2. A tap attached
   to the wrong bridge is an isolation failure, and nwd MUST fail closed if it
   cannot prove the bridge/VLAN mapping.
2. nwd MUST NOT accept a VM-supplied VLAN id or bridge name. Realization is
   derived from CP intent.
3. The uplink is shared infrastructure: nwd MUST NOT modify the uplink's own
   addressing or MTU as a side effect of creating a subinterface.
4. ARP/ND spoofing protection and the existing firewall policy remain in
   force; this contract does not weaken them.
5. `dhcp.mode = chv` on a multi-host L2 is a security-adjacent correctness
   bug (rogue leases), which is why it is a hard refusal.

## 9. Observability

| Metric | Type | Labels |
|---|---|---|
| `chv_network_health` | gauge | `network_id`, `status` |
| `chv_network_vlan_realized` | gauge | `node_id`, `network_id` |
| `chv_network_apply_total` | counter | `result`, `code` |
| `chv_network_mtu_mismatch_total` | counter | `network_id` |
| `chv_network_tap_precreate_failures_total` | counter | `node_id` |

Required logs: apply intent with generation, realized subinterface/bridge,
MTU validation result, refusal code. Required audit: network create/delete,
forced delete, DHCP mode change.

## 10. Examples

Valid access-mode network:

```json
{"network_id":"net-120","mode":"access","vlan_id":120,"uplink":"bond0",
 "l2_segment_id":"dc1-rack-a","bridge":"br-120",
 "ipv4":{"cidr":"10.20.120.0/24","gateway":"10.20.120.1"},
 "dhcp":{"mode":"external"},"dns":["10.20.0.53"],"mtu":1500,"migratable":true}
```

VLAN conflict:

```json
{"code":"VLAN_CONFLICT","node_id":"node-b","uplink":"bond0","vlan_id":120,
 "message":"vlan 120 on bond0 is already owned by network net-121"}
```

Multi-host CHV DHCP refusal:

```json
{"code":"DHCP_MULTI_HOST_FORBIDDEN",
 "message":"chv DHCP is single-host only; this cluster has 3 schedulable
 nodes. Use dhcp.mode=external."}
```

Migration preflight network check:

```json
{"check":"network","result":"ok","network_id":"net-120","vlan_id":120,
 "l2_segment_id":"dc1-rack-a","mtu":1500,"detail":"source and destination
 resolve the same L2 segment; tap pre-created on node-b"}
```

## 11. Open questions

1. Is `l2_segment_id` operator-declared only, or can it be probed (LLDP,
   CDP)? Probing is more honest but adds a dependency; v1 assumes declared.
2. Should `bridge` be globally unique or per-node? Per-node allows different
   naming conventions; it also allows a silent mismatch that only
   `l2_segment_id` catches.
3. How is a trunked VM NIC requested in a future version — a `trunk` mode with
   a `vlan_ids[]`, or a separate `VlanTrunk` object?
4. Do we need per-network DHCP relay configuration in v1, or is external DHCP
   assumed to be on-link?
5. Should MTU be a network field or inherited from the uplink with an explicit
   override? Inheritance risks silent drift.
6. Whether a network can be `migratable=true` while some nodes realize it as
   untagged; today the identity check would refuse.
