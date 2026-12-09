---
title: "E03 — VLAN-aware cluster networking"
labels:
  - p2
  - pre-production
program: cluster-1.0
wave: 3
depends_on:
  - E00
---

## 1. Summary

Implement access-mode VLAN networks: the schema fields, the additive
`TopologySpec` extension, realization in `chv-nwd`, DHCP/DNS posture, MTU
validation, and the migration-facing network invariants.

## 2. Goal

Two hosts can realize the same `(vlan_id, l2_segment_id)` network with the
same MTU, a VM tap attaches untagged to the VLAN bridge, and a NAT or
single-host DHCP network is refused for a migratable VM with a typed error.

## 3. Scope

- `vlan_id` (1–4094), `uplink`, `l2_segment_id`, `mtu`, `dhcp.mode` on the
  network object and on the wire.
- VLAN subinterface + bridge realization; untagged tap attach.
- CHV DHCP/DNS restricted to single-host, non-migratable networks.
- MTU validation on every realizing node.
- Design-time findings kept separate from runtime API errors.

## 4. Non-goals

- Trunked VM NICs, 802.1Q tagging in the guest (deferred).
- IPv6 tenant addressing (v1 makes no claim).
- VXLAN/overlay (ADR-021), SR-IOV, and passthrough.
- Firewall policy content; the existing dispatch is unchanged.

## 5. Dependencies

- E00 (flags, config). Independent of E01/E02, runs in parallel.

## 6. Design

One network has one VLAN. The realized bridge is per-network; the uplink
carries one subinterface per VLAN and is otherwise untouched. `l2_segment_id`
is the only proof that two hosts share an L2 — without it a network cannot be
`migratable=true`.

`TopologySpec` today carries `network_id`, `bridge_name`, `subnet_cidr`,
`gateway_ip`, `tenant_id`, `vni`, `overlay_type`; the new fields are additive
and generated code owns numbering. Tap creation keeps `NicSpec` unchanged and
attaches untagged.

### Files and crates

- `crates/chv-nwd-core/src/**` (topology apply, VLAN realization)
- `proto/node/chv-nwd-api.proto` (`TopologySpec`, `NicSpec`,
  `EnsureNetworkTopology`, `SendGratuitousArp`)
- `crates/chv-architecture-validate/src/model.rs` (network model fields)
- `crates/chv-architecture-validate/src/codes.rs` (design-time findings)
- `crates/chv-controlplane-service/src/overlay.rs` (network desired state)
- `crates/chv-webui-bff/src/handlers/networks.rs`
- `cmd/chvctl/src/**` (network create/update)
- `proposed: cmd/chv-controlplane/migrations/<next-free>_network_vlan_fields.sql`

## 7. Work breakdown

1. Schema + validation: range, uplink existence, CIDR/gateway, MTU.
2. Additive proto fields and nwd realization (subinterface, bridge, tap).
3. DHCP/DNS gating by node count and `migratable`.
4. MTU probe and cross-host comparison.
5. Runtime refusal codes + design-time finding separation.
6. CLI/BFF/UI surfacing, including a warning for `chv` DHCP on multi-node.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `VLAN_INVALID` | Outside 1–4094, `0`, `4095`, or non-integer | `InvalidArgument`, 400 |
| `VLAN_CONFLICT` | `(node, uplink, vlan)` owned twice, or bridge mismatch | `Conflict`, 409 |
| `UPLINK_MISSING` | Uplink absent on a realizing node | `InvalidArgument`, 409 |
| `DHCP_MULTI_HOST_FORBIDDEN` | `chv` DHCP on multi-node or duplicate scope on one L2 | `Conflict`, 409 |
| `MTU_MISMATCH` | Network MTU differs from uplink or peer host | `Conflict`, 409 |
| `NETWORK_UNSUPPORTED_FOR_MIGRATION` | NAT/overlay/trunk/passthrough or `chv` DHCP on a migratable network | `Unimplemented`, 409 |

Design-time codes (`VLAN_UNAVAILABLE`, `BRIDGE_UNAVAILABLE`,
`DHCP_RANGE_INVALID`, `IP_ALREADY_USED`) stay in the validator and MUST NOT be
merged with these runtime codes.

## 9. Tests and evidence

- Unit: VLAN range, conflict detection, DHCP gating, MTU comparison, design
  vs runtime code separation.
- Integration: apply intent twice (idempotent), change a VLAN (refused while
  taps attached), delete with `force` detaches and audits.
- 3-node lane: same VLAN realized on all three, tap attach, cross-host ping.
- 5-node lane: two VLANs on one uplink, MTU mismatch on one host detected and
  refused; no tap on the wrong bridge.
- Evidence (proposed): `docs/evidence/cluster-1.0/E03-vlan-networking.md` with bridge
  state, MTU probe output, and packet captures.

## 10. Risks and rollback

- Risk: a wrong-bridge tap is a tenant isolation failure. Mitigation: fail
  closed if the VLAN/bridge mapping cannot be proven; never repin silently.
- Risk: `chv` DHCP on a shared L2 hands out rogue leases. Mitigation: hard
  refusal, not a warning.
- Rollback: disable `network.vlan.enabled`; existing untagged networks keep
  working and VLAN intents are refused.

## 11. References

- `docs/specs/adr/032-cluster-network-vlan-model.md`
- `docs/specs/cluster/cluster-network-vlan-spec.md`
- `docs/specs/contracts/chv-network-model-v1.md` (§3–§5)
- `docs/specs/adr/021-*` (overlay boundary) and `docs/specs/adr/013-*`
  (datapath ownership)

**No capability claim.** Passing E03 proves access-mode VLAN realization, not
overlay or trunk support; the UI must not offer trunk or IPv6 tenant options.
