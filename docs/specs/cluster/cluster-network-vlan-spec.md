# Cluster Network VLAN Spec (access-mode VLAN per network)

**Status:** Proposed — 2026-12-08
**Owner:** `chv-nwd-core` (bridge/VLAN/tap realization) and `chv-controlplane-service` / BFF (network model, validation)
**Authority:** [ADR-021](../adr/021-stretched-l2-vxlan-her-wireguard-fabric.md) (overlay; adjacent, unchanged), [ADR-029](../adr/029-multi-host-dispatch.md) (dispatch to nwd via the agent); new ADR-032 `docs/specs/adr/032-cluster-network-vlan-model.md` (Proposed)

**Program:** [`docs/plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §D5 (Wave 3).
**Contract:** proposed [`chv-network-model-v1`](../contracts/chv-network-model-v1.md); field numbering owned there.
**Baseline evidence:** `networks` has no `vlan_id` column
(`cmd/chv-controlplane/migrations/0001_initial.sql:166-173`); `chvctl network create --vlan`
was removed because the capability was silently dropped (`CHANGELOG.md:1845`,
issue #372). This spec reintroduces it end-to-end, not as a no-op flag.

## 1. Purpose

Give each CHV network an optional 802.1Q VLAN tag realized in **access mode**:
`chv-nwd` creates a VLAN subinterface on the operator-configured uplink, a
bridge on top of it, and attaches an untagged tap per VM. This covers the normal
server-VLAN topology of the target 3–5 host cluster without trunked VM NICs or
VLAN-aware bridge filtering.

## 2. Scope

- `vlan_id` in the model and API (1–4094, nullable = untagged).
- Validation, uniqueness, and conflict rules.
- Access-mode realization: uplink, subinterface naming, bridge, tap.
- Explicit refusal of trunk requests.
- External DHCP/DNS requirement and its enforcement.
- Firewall posture (IPv4-only today) and MTU/jumbo validation.
- MAC/IP continuity and GARP across migration.
- State machine, data model, proto additions, failure modes.

## 3. Non-goals

- Trunked VM NICs, VLAN-aware bridge filtering (`bridge vlan`), or per-VM tag
  sets. A VM that needs a trunk is out of scope for v1 (brief §D5).
- Provider networks / OpenStack-style segmentation.
- VXLAN/overlay (ADR-021; design-only here).
- IPv6 tenant networking. Firewall is IPv4-only; no IPv6 isolation claim.
- Per-host dnsmasq for cluster networks (explicitly refused, §5.9).
- Private VLANs, QinQ, or tag translation.
- NAT for migratable VMs.

## 4. Terminology

| Term | Meaning |
|---|---|
| Uplink | Physical NIC (or bond) carrying tagged frames to the switch. |
| Access port | Switch port with one untagged VLAN; the host sees untagged frames. |
| Trunk port | Switch port carrying multiple tagged VLANs; out of scope. |
| Subinterface | nwd-managed `<uplink>.<vlan_id>` 802.1Q interface. |
| Bridge | `br-<net_id>` (existing naming; hashed to 15 chars when needed). |
| Untagged tap | VM tap enslaved to the bridge; CHV applies no tag. |
| Cluster network | A network with `node_id IS NULL` (fleet-wide) or shared by ≥2 nodes. |
| Network role | `management`, `migration`, `storage`, or `tenant`. A `migration` network is exclusive by construction. |
| MTU | L3 MTU; must match the switch and every host uplink. |

## 5. Architecture

### 5.1 `vlan_id`

- Nullable integer; `NULL` = untagged (existing behavior, default).
- Range **1–4094** inclusive; `0` (priority tagging) and `4095` (reserved) are
  invalid.
- Immutable after creation. Changing a VLAN id means creating a new network and
  migrating VMs; an update returns `CONFLICT`.
- Validated at the BFF/CP boundary and again in nwd before any interface is
  created; invalid input is `INVALID_ARGUMENT` with the field name.

### 5.2 Uplink

- `uplink_iface` is a network-level attribute (Proposed), required when
  `vlan_id IS NOT NULL`, optional for untagged networks (defaults to
  `nwd.default_uplink`).
- It MUST exist, be up, be a physical/bond device (not a bridge, tap, veth, or
  another VLAN subinterface), and must not be the management or migration
  interface.
- A node without the uplink reports `UplinkMissing`; the network is not
  schedulable there.

### 5.3 Uniqueness and conflict rules

| Rule | Enforcement |
|---|---|
| `(uplink_iface, vlan_id)` unique across networks | CP unique index; `CONFLICT` |
| One VLAN per network | At most one `vlan_id`; no tag lists |
| No collision with the migration network's VLAN | CP validation; `INVALID_ARGUMENT` |
| A `migration` role network carries only the migration stream | CP validation; a tenant/storage/management network on the same L2 is refused (`INVALID_ARGUMENT`) |
| Network `cidr` must not overlap another network on the same L2 | CP validation (warning if unknown); nwd refuses a duplicate gateway |
| Untagged networks on one uplink must not share a CIDR | CP + nwd duplicate-gateway check (existing rc.6 gate) |

`(uplink, vlan)` uniqueness is cluster-wide (all nodes), not per node. It
prevents two CHV networks from silently sharing a broadcast domain.

### 5.4 `dhcp_mode`

Proposed enum: `external` (required for cluster networks) | `chv` (single-host /
lab only) | `none`. `chv` is refused for a cluster network (§5.9); new cluster
networks default to `external`.

### 5.5 Realization (access mode)

`ApplyNetwork` (Proposed fields `vlan_id`, `uplink_iface`, `mtu`, `dhcp_mode`)
performs, idempotently:

1. **Validate** the uplink and tag; refuse if the uplink already belongs to
   another bridge (host-safety gate).
2. **Create subinterface** `<uplink>.<vlan_id>` with `ip link add link <uplink>
   name <uplink>.<vlan_id> type vlan id <vlan_id>`; bring it up.
3. **Create bridge** `br-<net_id>` and enslave the subinterface.
4. **Assign the gateway** (if this node owns it) and apply routing; no NAT for
   migratable networks.
5. **Taps** are created per VM on attach: `vm-<vm_id>-<idx>`, enslaved to
   `br-<net_id>`, **untagged**. CHV never sets a `pvid`/tag on the tap.
6. **Policy:** apply the nftables ruleset to the bridge (IPv4, §5.8).
7. **Persist** the topology journal (`/var/lib/chv/nwd/topologies`) so a restart
   re-converges.

Naming `<uplink>.<vlan_id>` follows the kernel convention (no CHV prefix) so
`ip link` output stays legible. Bridge/tap naming is unchanged.

### 5.6 Idempotence and drift

Re-applying the same desired state is a no-op. If the subinterface exists with
the wrong tag, nwd reports `VlanMismatch` and refuses to reuse it; it does not
delete a device it did not create without an explicit reconcile flag. A stale
tap (no VM) is removed on reconcile and counted as `StaleTapRemoved`.

### 5.7 Trunk refusal

A request with `trunk: true`, multiple VLAN ids, or a per-VM tag list is refused
with `VLAN_TRUNK_UNSUPPORTED` (`Unimplemented`). There is no partial
implementation: the API field does not exist in v1, and a client sending an
unknown field gets a validation error rather than a silent drop (the #372
failure mode). Documentation MUST NOT imply trunking is supported.

### 5.8 Firewall posture

- Tenant policy is **IPv4-only**: nftables rules match `ip`, not `ip6`. IPv6
  traffic on a CHV network is neither filtered nor isolated by CHV.
- An operator MUST NOT enable IPv6 on a tenant VLAN expecting CHV policy
  enforcement. The UI/CLI warns when a network has host-level IPv6; the API
  returns `IPV6_UNSUPPORTED` for IPv6-specific policy fields.
- The empty-ruleset baseline (DP4: DHCP/DNS/conntrack allowed, default deny) is
  IPv4-only as well.
- The support matrix records "tenant firewall: IPv4 only"; this is a documented
  limitation, not a hidden one.

### 5.9 DHCP/DNS enforcement

Cluster networks MUST use **external DHCP/DNS**. Running dnsmasq on more than
one host for the same L2 produces duplicate DHCP servers, conflicting leases,
and split DNS; the brief makes this a correctness requirement.

1. CP validation refuses `dhcp_mode = chv` for a cluster network with
   `DHCP_MODE_CLUSTER_UNSUPPORTED`.
2. nwd refuses the same at `ApplyNetwork` and MUST NOT start a dnsmasq child
   even if a stale desired state asks for it.
3. Migration preflight refuses if the destination would need CHV DHCP for the
   VM's network (`MIGRATION_UNSUPPORTED_NETWORK`).
4. The UI disables "CHV DHCP" for cluster networks and shows: "Cluster networks
   require external DHCP/DNS; CHV will not run a DHCP server for this network."

`dhcp_mode = chv` remains for single-host/lab installs where exactly one host
owns the L2. Guest DNS is whatever the external DHCP server hands out; CHV runs
no resolver for cluster networks. `dhcp_mode = none` requires static guest
configuration.

### 5.10 MTU and jumbo frames

- `mtu` is a network attribute (Proposed, default 1500) and MUST be identical on
  every host realization and the switch path.
- Validation: `uplink MTU >= network MTU`; subinterface and bridge inherit the
  network MTU; the tap MTU is set to it.
- Jumbo (9000) is validated, not assumed. A node whose uplink reports a smaller
  MTU marks the network `MtuMismatch` and refuses attach. The inventory
  `underlay_mtu` field (`proto/controlplane/control-plane-node.proto:40-42`) is
  the migration-preflight input.
- End-to-end PMTUD is the guest's responsibility; CHV guarantees the L2 MTU,
  not PMTUD. Fragmented jumbo frames are a qualification failure.
- nwd MUST NOT silently clamp: a mismatch is a refusal naming both MTUs.

### 5.11 MAC/IP continuity and GARP

The VM MAC is CHV-assigned and stable across migration. nwd creates the
destination tap with the same MAC; the source tap is removed after cutover. The
guest IP is unchanged; no DHCP re-lease is required at cutover, but a renewal
must reach the external server. Destination nwd sends a gratuitous ARP after the
VM is Running (reuse the post-migration GARP path); GARP is best-effort, and a
switch that ignores it learns from the next frame. nwd refuses a tap whose MAC
is already active on the same local bridge; the CP refuses two VMs with the same
MAC on one network.

## 6. State machines

### 6.1 Network realization (per node)

```text
 Pending ─► Validating ─► Realizing ─► Ready
                │              │          │ drift detected
                │ invalid      │ error    ▼
                ▼              ▼       Degraded ──resolved──► Ready
             Refused        Failed
                                  │ operator removes tap/subif
                                  ▼
                              Removing ─► Absent
```

- `Pending`/`unknown` is never treated as ready and blocks placement.
- `Degraded` covers `UplinkMissing`, `MtuMismatch`, and `VlanMismatch`; existing
  VMs are not moved automatically.
- `Ready` requires the subinterface, bridge, and per-node observed row to agree.

### 6.2 Tap lifecycle

`Absent → Creating → Attached → Detaching → Absent`. A tap left in `Creating`
by a crashed nwd is removed on reconcile and reported `StaleTapRemoved`; it is
never reused for a new VM because it may carry old MAC/policy state.

## 7. API and proto surface

`CreateNetwork`/`UpdateNetwork` (Proposed fields; numbering in the contract):

| Field | Type | Notes |
|---|---|---|
| `vlan_id` | optional uint32 | 1–4094; immutable |
| `uplink_iface` | optional string | required with `vlan_id` |
| `dhcp_mode` | enum | `external` \| `chv` \| `none` |
| `mtu` | uint32 | default 1500 |
| `trunk` | — | **not present**; unknown-field rejection |

`chvctl network create --vlan <id> --uplink <if> --dhcp external --mtu 1500`
restores the flag removed in #372, now backed by the full path.

nwd `ApplyNetwork` / `RemoveNetwork` / `GetNetworkState` (existing
`NetworkService`, `proto/node/chv-nwd-api.proto:162`) gain `vlan_id`,
`uplink_iface`, `mtu`, `dhcp_mode`, and an observed `realization` block
(`subinterface`, `bridge`, `tap_count`, `mtu`, `last_error`). `RemoveNetwork`
refuses while any tap is attached (`NETWORK_IN_USE`) and removes the
subinterface and bridge it created, in that order.

## 8. Data model

Additive to `networks` (`0001_initial.sql:166`):

| Column | Type | Meaning |
|---|---|---|
| `vlan_id` | integer NULL | 1–4094; NULL = untagged |
| `uplink_iface` | text NULL | uplink device name |
| `dhcp_mode` | text NOT NULL | `external` default for cluster networks |
| `mtu` | integer NOT NULL DEFAULT 1500 | L3 MTU |

New/changed tables:

- `network_observed_state` (exists): add `realization_json`, or normalize into
  `vlan_realization(node_id, network_id, subinterface, bridge, mtu, state,
  last_error, observed_at)`. Per-node rows are required because "realized" is a
  per-host fact.
- Unique index `(uplink_iface, vlan_id)` where `vlan_id IS NOT NULL`.
- `networks.node_id` semantics are unchanged: `NULL` = fleet-wide.
- Observed state is `unknown` until the node reports; unknown is not "ready" and
  blocks placement, by the same truth rules as
  [`mode-feature-matrix`](../ops/mode-feature-matrix.md).

## 9. Failure modes and recovery

| Failure | Symptom | Handling |
|---|---|---|
| Missing uplink | `UplinkMissing` | Network unschedulable there; existing VMs not moved; operator fixes and re-applies. |
| VLAN mismatch | Subinterface up, no L2, DHCP never answers | nwd cannot detect switch config from the host; reports `realization: up`, health `Unknown` (never `Healthy`); UI shows "verify switch access-port VLAN". Optional gateway ARP probe is Proposed and off by default. |
| Duplicate VLAN | Two networks, same `(uplink, tag)` | Refused at the CP by the unique index; pre-index data is an integrity error and neither is realized until resolved. |
| DHCP conflict | Two servers on one L2 | Prevented by §5.9; alert if `dhcp_mode=chv` is ever observed on a cluster network. |
| MTU mismatch | Guest connectivity breaks on large frames | Attach refused on the mismatched node; migration preflight refuses; silent clamping forbidden. |
| Stale tap | Leftover `vm-*` device | Removed on reconcile, counted, never reused (§6.2). |
| Stale subinterface/bridge | Wrong tag or foreign members | nwd reports `VlanMismatch`/`ForeignBridgeMember` and refuses to delete devices it did not create; network stays degraded. |
| nwd crash mid-realization | Partial topology | Durable journal replays desired state; partial devices are reported, not hidden. |

## 10. Security

- VLANs are **L2 isolation only**; they are not a substitute for the tenant
  firewall and do not isolate traffic the switch routes between VLANs. The
  support matrix says so.
- No trunking means a guest cannot tag frames: the tap is untagged and the
  bridge has no VLAN filtering. A guest sending tagged frames has them treated
  as data and dropped by policy; the spec claims no more than that.
- The uplink must not be the management or migration interface; nwd validates
  and refuses, preventing tenant VLANs from carrying control-plane traffic.
- MAC spoofing inside a guest is a tenant-isolation concern handled by the IPv4
  firewall/port security where available; CHV does not implement MAC
  anti-spoofing in v1 (documented).
- `dhcp_mode=chv` on a cluster network is a security-relevant misconfiguration
  (rogue DHCP); it is refused, not warned about.
- All new fields are validated server-side; unknown fields are rejected (no
  silent drop, per #372).

## 11. Observability

| Metric (Proposed) | Type | Labels |
|---|---|---|
| `chv_network_realization_state` | gauge | `network_id`, `node_id`, `state` |
| `chv_network_vlan_tag` | gauge | `network_id` (informational) |
| `chv_network_uplink_up` | gauge | `node_id`, `uplink` |
| `chv_network_mtu_mismatch_total` | counter | `network_id` |
| `chv_network_stale_taps_removed_total` | counter | `node_id` |
| `chv_network_dhcp_mode_chv_cluster_total` | counter | `network_id` (must stay 0) |

Logs: realization steps with `network_id`, `node_id`, `vlan_id`, `uplink`;
every refusal with its typed reason. Alerts: any cluster network with
`dhcp_mode=chv`; `UplinkMissing` > 5 min; `MtuMismatch`.

## 12. Performance and SLO

- Network realization p99 < 5 s per node after desired state is applied.
- Attach (tap creation + policy) p99 < 1 s.
- GARP emitted within 100 ms of destination Running.
- No throughput claim: VLAN tagging overhead is negligible, but CHV makes no
  bandwidth number in this program.
- Reconcile of 1,000 stale taps < 30 s (bounded, measured in qualification).

## 13. Rollback

`network.vlan.enabled` defaults off. Disabling stops new VLAN network creation;
existing realizations remain until explicitly removed. A restart while the gate
is disabled preserves a journaled access topology (no re-apply), warns, and
keeps nwd serving so a disabled gate cannot become a crash/respawn loop. `vlan_id` is immutable,
so rolling back a bad tag means creating a new network, migrating eligible VMs,
and removing the old one after taps detach. `RemoveNetwork` refuses while taps
exist; there is no "force remove" in v1 (force would silently orphan guest
connectivity). Downgrading to a CHV version without `vlan_id` is not supported
inside a rolling upgrade; the compatibility matrix records this
([rolling-upgrade spec](rolling-upgrade-spec.md) §5).

## 14. Qualification

1. 3-node lane: one access-mode VLAN network; VMs on all three nodes get DHCP
   from an external server; ARP/ping across hosts on the same VLAN.
2. Negative: trunk refused at API and nwd; `dhcp_mode=chv` on a cluster network
   refused at API and nwd; duplicate `(uplink, vlan)` refused.
3. MTU: 9000 end-to-end passes; a 1500 uplink with a 9000 network refuses attach
   and migration with `MtuMismatch`.
4. Migration: guest keeps IP/MAC; GARP observed; no duplicate MAC; no DHCP
   conflict.
5. Stale tap/subinterface drills: kill nwd mid-realization; reconcile converges
   without deleting foreign devices.
6. IPv4-only limitation asserted by a test that IPv6 policy fields are refused
   and by a documented negative (IPv6 traffic is not filtered).
7. Evidence under `docs/evidence/cluster-1.0/`.

## 15. Open questions

1. Is `uplink_iface` per network or per node (heterogeneous uplinks)? v1 assumes
   one name cluster-wide.
2. Should CHV own switch configuration (NetBox/API) or only document it?
   Currently document-only.
3. Is a gateway reachability probe worth the false-negative risk?
4. Do we need per-node MTU overrides for mixed hardware?
5. Resolved: the migration network is an explicit network record with
   `role = migration`, exclusive of tenant/storage/management traffic. It is
   not a reserved range or a bare config key (D-CL7).
6. Does `dhcp_mode=chv` survive at all once cluster mode is enabled, or is it
   removed for all networks?
7. Should the UI block IPv6 configuration entirely, or warn and allow?
