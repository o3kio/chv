# ADR-032 — Cluster Network and VLAN Model

## Status

Proposed — 2026-12-08. Drafted for the `cluster-1.0` program
([brief](../../plans/2026-12-08-chv-cluster-program-brief.md) D5) and its
timeline ([transition plan](../../plans/2026-11-02-multihost-and-volvisor-transition.md)).

Relationship to existing decisions:

- **Extends** [ADR-005](005-network-service-model.md): the network service
  model (tenant network → subnet → bridge → taps, optional DHCP/NAT/firewall)
  is retained; this ADR adds the cluster-scoped VLAN binding and the L2 rules
  that multi-host migration requires.
- **Adopts** [ADR-021](021-stretched-l2-vxlan-her-wireguard-fabric.md)'s
  exclusion: overlay/VXLAN is not a substrate for migratable VMs. VXLAN
  remains available for non-migratable networks per ADR-013/ADR-021.
- **Implements the missing half of #517** (real VLAN support). #517 tracks the
  fact that VLANs exist in the design model and NetBox projection but not in
  the datapath; this ADR defines what "implemented" means for the cluster.
- **Consumed by** [ADR-033](033-live-migration-shared-storage.md) (network
  preflight and cutover), [ADR-030](030-cluster-topology-and-control-plane-availability.md)
  (node readiness). The former ADR-034 fenced-node replacement consumer is
  superseded by ADR-051/E14; network facts remain consumed by node readiness,
  placement, migration, and verification.
- **Does not amend** ADR-004, ADR-011, ADR-028, or ADR-029.

## Context

### 1. VLANs exist on paper and not in the datapath

The architecture designer models a VLAN per network
(`crates/chv-architecture-validate/src/model.rs:127`, `vlan_id: Option<u32>`)
and the fleet checks already define `VLAN_UNAVAILABLE`
(`crates/chv-architecture-validate/src/fleet/checks/network.rs:1-15`), but
those checks are downgraded to warnings because the runtime cannot answer the
question. The read model says so explicitly: bridge name and VLAN id are "not
modeled in the live schema yet (the agent inventory does not surface them), so
the corresponding fields stay `None`"
(`crates/chv-controlplane-store/src/networks.rs:6-15`, `vlan_id` field at
`networks.rs:25-27`).

On the node side the same gap appears three times:

- `TopologySpec` carries `network_id`, `tenant_id`, `bridge_name`,
  `namespace_name`, `subnet_cidr`, `gateway_ip`, `options`, `vni`,
  `overlay_type`, and `fabric` — but no VLAN field
  (`proto/node/chv-nwd-api.proto:16-30`).
- `LinuxExecutor::ensure_topology` creates a bridge, brings it up, and assigns
  the gateway address; there is no VLAN sub-interface and no tagging
  (`crates/chv-nwd-core/src/executor.rs:1279-1330`).
- The only mention of "uplink" in the node crates is a TODO about a declared
  uplink in the exposure API (`executor.rs:1232`).

NetBox projection already sends VLAN objects
(`crates/chv-controlplane-service/src/netbox_projection_worker_tests.rs`), so
the operator-visible model can disagree with the wire. That is the worst of
both worlds: the design says "VLAN 42", the host runs an untagged bridge.

### 2. Migration forces an L2 decision

[ADR-033](033-live-migration-shared-storage.md) moves memory over TCP and
leaves the disk in place. To keep the guest's IP address, MAC address, ARP
cache entries, and established flows, the guest's NIC must land on the **same
IPv4 subnet in the same broadcast domain** on the destination host. The guest
is not reconfigured during migration.

That rules out, for migratable networks:

- overlay/VXLAN encapsulation (ADR-021 rejects it for this use, and the guest
  MAC/ARP behavior through a VXLAN dataplane is unqualified);
- NAT (conntrack state is host-local; return traffic follows the old host);
- routed L3 mobility schemes (LISP/EVPN) — not implemented and out of scope.

What remains is a stretched L2 segment, and the only mechanism the target
environment actually provides is **802.1Q VLANs on a trunked switch port**.

### 3. Network roles must be separable

A cluster has at least four traffic classes that must not share a flat L2:

| Role | Traffic | Notes |
|---|---|---|
| `management` | CP → agent gRPC, inventory, console | ADR-029 listeners |
| `migration` | Cloud Hypervisor migration TCP (49152–49200) | isolated in v1 (ADR-033); native mTLS required for `tcp:` by ADR-056 (implemented fail-closed in #1246; unqualified) |
| `storage` | NFS mount (ADR-031) | latency-sensitive |
| `tenant` | guest data | one or more per tenant |

If management and tenant share a VLAN, a compromised guest is one ARP-spoof
away from the control plane. If migration shares tenant, a plaintext memory
stream is on the tenant segment. The model must let the operator separate
them, and must be able to prove separation from inventory. For **migration**
this is not optional: a `migration` role network MUST be exclusive, and a
deployment that combines migration with tenant, storage, or management traffic
is refused by preflight (D-CL7). There is no `transport.security` toggle and no
insecure override. [ADR-056](056-migration-memory-stream-tls.md) (implemented
fail-closed in #1246; unqualified) requires Cloud Hypervisor v53 native mTLS
via `tls_dir` for every `tcp:` migration in addition to this isolation; TLS
does not relax role
separation or make the migration network shareable. `unix:` same-node
migration is unchanged.

### 4. Hard constraints in the tree

1. **The firewall is IPv4-only.** The rendering engine accepts only IPv4 CIDRs
   and emits `ip saddr` rules (`crates/chv-nwd-core/src/firewall.rs:19-26`);
   the NAT path says the same (`firewall.rs:790`). There is no IPv6 rule
   rendering and no NDP/RA handling. Enabling IPv6 on a tenant network would
   silently bypass the firewall.
2. **DHCP is per-host dnsmasq.** `crates/chv-nwd-core/src/dhcp.rs` runs one
   dnsmasq per network per host (`dhcp-{network_id}.conf`,
   `dnsmasq-{network_id}.hosts`). Two hosts serving the same subnet means two
   DHCP servers on one L2.
3. **The bridge gateway is assigned per host.** `ensure_topology` adds
   `gateway_ip` to the bridge (`executor.rs:1320-1345`). On a shared L2 this
   would be the same IP on multiple hosts — a duplicate-address conflict, not
   a gateway.
4. **There is no VLAN fact in inventory.** The designer's `VLAN_UNAVAILABLE`
   check cannot be promoted from warning to error until the agent reports the
   VLANs it actually has (`checks/network.rs:4-15`).

## Decision

### 1. VLAN binding

Every CHV network MAY carry `vlan_id ∈ [1, 4094]` or `null`.

- `1–4094` — the network is carried as a tagged VLAN on the host uplink.
- `null` — the network is untagged on the uplink's native VLAN. Legal for
  single-host and lab use; in a cluster it is allowed only when the operator
  explicitly records `untagged = true`, because two untagged networks on one
  uplink silently merge.
- `0` and `4095` are reserved and MUST be refused.

`vlan_id` is a property of the **network**, not of a NIC. A VM attaches to a
network; the network's VLAN determines the tag. There is no per-NIC VLAN
override in v1.

The control plane MUST persist `vlan_id`, expose it in the network API and
read model, and refuse a cluster network whose `vlan_id` is unset unless
`untagged = true` was declared.

### 2. Access mode, not trunking

v1 implements **access mode per network**:

1. Operator config declares one or more uplink interfaces per host
   (`network.uplinks = [{ name, roles }]`); an uplink may serve several roles.
2. For a tagged network the agent creates a VLAN sub-interface:
   `ip link add link <uplink> name <uplink>.<vlan_id> type vlan id <vlan_id>`,
   inherits the uplink MTU, and brings it up.
3. The agent creates one Linux bridge per network (name from the network, as
   today) and enslaves the sub-interface as the bridge's uplink port.
4. VM taps attach to that bridge and see **untagged** frames. The guest is
   VLAN-unaware; tagging happens in the host sub-interface.
5. The switch port toward the host is configured by the operator as a trunk
   carrying exactly the cluster's VLANs. The untagged native VLAN on that port
   MUST NOT also be used by a CHV tagged network.

No 802.1Q trunk is presented to a guest, and no VLAN-aware bridge filtering
(`vlan_filtering 1`, per-port PVIDs) is used in v1. Multi-VLAN on one uplink is
expressed as multiple sub-interfaces, one per network. This is deliberate:
`vlan_filtering` changes the bridge forwarding model, and nothing in the
program needs guest-visible tags.

### 3. L2 adjacency contract for migratable networks

A network with `migratable = true` MUST satisfy, on every host that can receive
its VMs:

- same `vlan_id` (or both untagged on the same native VLAN);
- same `subnet_cidr` and same prefix length;
- same broadcast domain — the operator must confirm the switch fabric does not
  partition the VLAN between racks;
- MTU equal to the network's `mtu` on the whole path (§7).

A network that cannot satisfy these is `migratable = false`. VMs on it are not
live-migratable, and ADR-033 preflight refuses them.

### 4. Gateway ownership

For a **migratable** network the default gateway MUST be an external router on
the VLAN (or a dedicated gateway appliance). CHV MUST NOT assign
`gateway_ip` to the bridge on more than one host in the same broadcast domain.

The existing per-host gateway assignment (`executor.rs:1320-1345`) remains
valid only for host-local (`migratable = false`) networks. The agent MUST refuse
to assign a gateway address when the network is migratable, and the control
plane MUST refuse to create a migratable network with a CHV-owned gateway.
This closes a duplicate-IP failure that would otherwise appear only at the
second host.

### 5. DHCP and DNS

- Migratable networks MUST use **external DHCP/DNS**: either static addressing
  for the guest, or a central DHCP server reached through a relay on the VLAN.
- CHV's dnsmasq (`crates/chv-nwd-core/src/dhcp.rs`) MUST NOT be started for a
  network with `migratable = true`. The agent refuses; the control plane
  refuses the network definition.
- **Two DHCP servers on one L2 are forbidden.** This includes two CHV hosts
  with `dhcp_mode = chv` on the same VLAN and a CHV dnsmasq beside an external
  DHCP server. The rule is enforced at definition and at preflight, and
  documented as an operator responsibility for external servers.
- For host-local networks CHV DHCP remains available and per-host, unchanged.

### 6. NAT

- **No NAT for migratable VMs.** NAT is conntrack state on the source host;
  after migration, established flows and inbound port-forwards break, and
  return traffic can be delivered to the old host.
- NAT is allowed only on networks with `migratable = false`. ADR-033 preflight
  refuses a VM with any NIC on a NAT network.
- Tenant egress SNAT, if required, belongs on the external router/firewall that
  owns the VLAN.

### 7. MTU

- `mtu` is per network, default 1500, range 1280–9000.
- The uplink MTU MUST be ≥ the network MTU. The sub-interface, bridge, and tap
  all inherit/set the network MTU.
- Jumbo frames (9000) are permitted only when the operator declares the whole
  path — uplink, switch, router — as jumbo. The storage network is the
  expected user.
- Migration preflight compares source and destination MTU for every VM NIC
  network and refuses a mismatch. A 9000-MTU guest landing on a 1500 path
  blackholes large packets, and the failure looks like an application bug.

### 8. Address family

**IPv4 first; IPv6 deferred.**

- A network with an IPv6 subnet, IPv6 gateway, or IPv6 DHCP/RA request MUST be
  refused in v1. The firewall renders IPv4 only (`firewall.rs:19-26`), so an
  IPv6 network would be an unfiltered path.
- Dual-stack is not offered. Enabling IPv6 is a separate decision that must
  land IPv6 nft rendering, NDP/RA handling, and IPv6 DHCP first.
- The refusal MUST be typed and visible, not a silent IPv4-only instantiation.

### 9. Cutover behavior (interface to ADR-033)

The network side of a live migration is:

1. **Pre-create the destination tap** before the final pause, attach it to the
   destination bridge, and leave it down.
2. At cutover, bring the tap up, then have the destination agent emit a
   gratuitous ARP for the guest IPv4 address from the guest MAC (and let the
   guest OS emit its own on resume). The GARP refreshes switch CAM tables and
   peer ARP caches; without it, traffic can blackhole until aging.
3. The source tap is removed only after the destination is confirmed up.
4. The destination must already have the network realized (`NetworkReady`);
   realizing a VLAN/bridge during cutover is not allowed.

GARP is best-effort and its effect is measured as part of the migration
blackout (ADR-033), not assumed.

### 10. Security posture

VLAN is **segmentation, not a security boundary**. Tenant isolation still
depends on the nft rules and on the operator's switch configuration. Two
residual risks are stated rather than hidden:

- the firewall is IPv4-only, so IPv6 MUST stay disabled (§8);
- a mis-trunked switch port can bridge two tenant VLANs, and CHV cannot detect
  that from the host. Inventory records the VLAN, not the switch's forwarding
  state.

### 11. Readiness and inventory

`NetworkReady` (ADR-003) for a node requires, per network: uplink present,
sub-interface present with the expected VLAN, bridge up with the sub-interface
enslaved, MTU matching, gateway posture valid, DHCP posture valid, and no
address overlap. The agent reports bridges, VLANs, MTUs, uplinks, and the
per-network realization state in inventory; the control plane sets
`network_facts_complete = true` and the designer's `BRIDGE_UNAVAILABLE` /
`VLAN_UNAVAILABLE` checks promote from warning to blocking error
(`checks/network.rs:33-49`).

## Consequences

### Positive

- Migratable VMs keep IP/MAC/flows across hosts without guest reconfiguration.
- Management, migration, storage, and tenant traffic become separable and
  provable from inventory.
- The designer's VLAN model and the datapath agree instead of diverging.
- The duplicate-gateway and duplicate-DHCP failure modes are refused at
  definition time rather than discovered at the second host.
- #517 gets a concrete, testable definition instead of "add VLAN support".

### Negative

- The operator must configure switch trunks and an external gateway/DHCP for
  migratable networks. That is real work and a new source of deployment error.
- One VLAN per network limits density: a host with 30 tenant networks needs 30
  sub-interfaces and 30 trunk VLANs.
- Access mode means a guest cannot do its own tagging, which some network
  appliance workloads expect.
- IPv6 is unavailable on tenant networks until the firewall work lands.
- Extra inventory surface and readiness checks lengthen node bring-up.

### Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Switch port mis-trunked; VLANs merge or leak | Medium | High (isolation) | Inventory records VLAN; operator runbook; qualification uses a managed switch and capture evidence; no claim that CHV can detect switch forwarding |
| Same `gateway_ip` assigned on two hosts | Medium | High (duplicate IP) | Refuse CHV gateway on migratable networks; external gateway contract; preflight check |
| Two dnsmasq on one L2 | Medium | Medium (guest outage) | Refuse CHV DHCP on migratable networks; definition-time and preflight checks |
| MTU mismatch blackholes jumbo traffic | Medium | High | MTU in inventory; preflight compare; qualification with 9000→1500 negative test |
| GARP not emitted or filtered; post-cutover blackout | Medium | Medium | Best-effort GARP from destination tap + guest; blackout measured in ADR-033; no zero-blackout claim |
| IPv6 enabled "just for testing" bypasses firewall | Low | High | Typed refusal; release note; config validation; IPv6 work tracked separately |
| VLAN exhaustion at high tenant density | Low | Medium | Documented per-host network limit; no claim above it |
| `vlan_filtering` "quick fix" changes forwarding | Low | Medium | Explicit non-goal; PR review rule for `executor.rs` bridge setup |

## Alternatives considered

| Alternative | Why rejected |
|---|---|
| VLAN-aware bridge with per-port PVIDs and guest trunks | Changes the forwarding model, adds a bridge configuration surface, and nothing in the program needs guest-visible tags. Access mode + one sub-interface per network is simpler and testable. |
| Open vSwitch | New daemon, new dependency, new failure mode; Linux bridge + VLAN sub-interfaces cover the requirement at this scale. |
| VXLAN/overlay for migratable VMs | Explicitly excluded by ADR-021; guest MAC/ARP behavior through the overlay is unqualified, and it adds an encap MTU problem on top of the migration problem. |
| macvlan/ipvlan | No bridge, so no host-side tap semantics, no firewall hook point, and migration requires re-creating the interface with different behavior. |
| Per-host NAT for tenant egress | Breaks established flows and inbound forwarding across migration; host-local conntrack state is the wrong model for a mobile VM. |
| CHV dnsmasq for migratable networks | Two DHCP servers on one L2 after the first migration; lease state is host-local. External DHCP or static addressing is required. |
| Routed L3 with host routes / LISP / EVPN | Not implemented, needs a controller and a mapping system; out of scope for a 3–5 host SMB cluster. |
| IPv6-first or dual-stack | The firewall cannot render IPv6; shipping dual-stack would create an unfiltered path. Deferred until the firewall work lands. |
| Per-NIC VLAN override | Multiplies the network model and makes VM placement depend on NIC-level facts; the network is the right granularity. |

## Implementation plan

Mapped to the program waves (brief §6).

**Wave 0 — Model and schema**

- Proposed migration (next free number at implementation time):
  `networks.vlan_id` (nullable, `CHECK (vlan_id BETWEEN 1 AND 4094)`),
  `networks.mtu`, `networks.migratable`, `networks.dhcp_mode`,
  `networks.untagged`, `networks.role`.
- Proto (additive): `TopologySpec.vlan_id`, `TopologySpec.mtu`,
  `TopologySpec.migratable`, `TopologySpec.role`; `NicSpec` unchanged.
- Config: `network.uplinks = [{ name, roles, mtu }]`; fail closed when a
  migratable network has no uplink that serves the `tenant` role.
- Read model: populate `bridge` and `vlan_id` in `NetworkRepository` instead of
  hard-coding `None` (`networks.rs:6-27`).

**Wave 4 — Datapath**

- `ensure_topology`: create/reuse the VLAN sub-interface, enslave it to the
  bridge, set MTU on sub-interface/bridge, skip gateway assignment for
  migratable networks, refuse dnsmasq for migratable networks.
- Teardown is idempotent and removes sub-interfaces it created; a pre-existing
  sub-interface with the wrong VLAN is a hard error, never silently adopted.
- GARP helper on the destination tap (cutover path), used by ADR-033.
- Inventory facts: bridges, VLANs, uplinks, MTUs, per-network realization.
  `vlan-access` is advertised only when the gate is enabled, an uplink is
  declared, and a read-only host probe proves 8021q VLAN support; nwd refuses
  tagged topology staging pre-flight when that support is unproven (#1398).

**Wave 5 — Migration integration**

- Preflight (ADR-033): VLAN equality, subnet equality, MTU equality, no NAT,
  no CHV DHCP, destination `NetworkReady`.
- Destination tap pre-creation and post-cutover GARP wiring.

**Wave 6/7 — Backup and (historical) HA**

- Backup reads network metadata; no datapath change. The superseded ADR-034
  replacement placement direction would have read the same network facts;
  ADR-051/E14 does not propose automatic replacement placement or VM restart.

**Wave 8 — Qualification**

- Managed-switch lab with two hosts, one trunk, several VLANs; capture-based
  tag evidence; negative tests for every refusal above.

## Qualification gates

Evidence artifacts under `docs/evidence/cluster-1.0/032-vlan-network/`.

1. **Tag correctness**: two hosts on the same `vlan_id`; guest-to-guest ping
   succeeds; `tcpdump -e` on the uplink shows the 802.1Q tag; `tcpdump` on the
   tap shows untagged frames only.
2. **VLAN separation**: guest on VLAN A cannot reach guest on VLAN B with the
   same subnet; ARP does not cross; evidence includes both captures.
3. **Untagged path**: `vlan_id = null, untagged = true` works on a lab
   native VLAN; two untagged networks on one uplink are refused at definition.
4. **Wrong VLAN**: a host configured for the wrong VLAN never reaches
   `NetworkReady`; `VLAN_UNAVAILABLE` fires as a blocking error once
   `network_facts_complete = true`.
5. **Duplicate gateway refusal**: defining a migratable network with a
   CHV-owned gateway is refused; an external gateway works across migration.
6. **DHCP conflict refusal**: `migratable = true` + `dhcp_mode = chv` refused;
   external DHCP lease survives migration; two dnsmasq on one L2 is refused
   or detected and reported.
7. **NAT refusal**: a VM with a NIC on a NAT network cannot be migrated;
   typed preflight error names the NIC.
8. **MTU**: 9000-MTU network with a 1500 uplink is refused at realization;
   migration from a 9000 host to a 1500 host is refused at preflight; matching
   jumbo path passes a large-packet probe.
9. **GARP/cutover**: destination tap pre-created and down before pause;
   after cutover a GARP is observed and the measured blackout is recorded.
10. **IPv6 refusal**: an IPv6 subnet/gateway/RA request is refused with a
    typed error; no unfiltered IPv6 path exists on a tenant network.
11. **Inventory promotion**: with complete network facts, `BRIDGE_UNAVAILABLE`
    and `VLAN_UNAVAILABLE` are blocking; with incomplete facts they are
    warnings and the UI says verification is deferred.
12. **Role separation**: management, migration, storage, and tenant on distinct
    VLANs; a tenant guest cannot reach the management listener; capture
    evidence.

## Related documents

- [ADR-005 — Network Service Model](005-network-service-model.md)
- [ADR-013 — Network Overlay (VXLAN/eBPF)](013-network-overlay-vxlan-ebpf.md)
- [ADR-021 — Stretched-L2 VXLAN / WireGuard Fabric](021-stretched-l2-vxlan-her-wireguard-fabric.md)
- [ADR-003 — Node State Machine](003-node-state-machine.md) (`NetworkReady`)
- [ADR-029 — Multi-Host Dispatch](029-multi-host-dispatch.md)
- [ADR-030 — Cluster Topology and Control-Plane Availability](030-cluster-topology-and-control-plane-availability.md)
- [ADR-031 — Shared-Storage Migration Substrate](031-shared-storage-migration-substrate.md)
- [ADR-033 — Live Migration on Shared Storage](033-live-migration-shared-storage.md)
- [ADR-056 — Native TLS for the Cloud Hypervisor Migration Memory Stream](056-migration-memory-stream-tls.md)
- [ADR-034 — HA Fencing and Failure Recovery](034-ha-fencing-and-failure-recovery.md)
  (superseded by ADR-051)
- [`../../plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §4 D5, §6
- [`../../DEPLOYMENT-ARCHITECTURE.md`](../../DEPLOYMENT-ARCHITECTURE.md) §3, §7
- `proto/node/chv-nwd-api.proto:16-30` (`TopologySpec`)
- `crates/chv-nwd-core/src/executor.rs:1279-1345` (bridge/gateway realization)
- `crates/chv-nwd-core/src/dhcp.rs` (per-host, per-network dnsmasq)
- `crates/chv-nwd-core/src/firewall.rs:19-26,790` (IPv4-only rendering)
- `crates/chv-controlplane-store/src/networks.rs:6-27` (VLAN not modeled)
- `crates/chv-architecture-validate/src/fleet/checks/network.rs`
  (`BRIDGE_UNAVAILABLE`, `VLAN_UNAVAILABLE`, `network_facts_complete`)
- `docs/specs/cluster/cluster-network-vlan-spec.md` (specification, same program)
