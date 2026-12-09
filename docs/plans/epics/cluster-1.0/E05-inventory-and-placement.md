---
title: "E05 — Cluster inventory and placement primitives"
labels:
  - p2
  - pre-production
program: cluster-1.0
wave: 3
depends_on:
  - E00
---

## 1. Summary

Add the durable cluster inventory and placement primitives: capacity, labels,
storage classes, network capabilities, anti-affinity, and generation-fenced
placement records. No scheduler beyond explicit placement and a documented
least-allocated tie-break.

## 2. Goal

The control plane records what each node can host, refuses a request that no
node can satisfy, and commits exactly one placement per VM atomically with the
operation that changed it.

## 3. Scope

- Inventory fields: vCPU, memory, storage classes, network capabilities,
  hypervisor capabilities, authority mode, labels.
- Placement record with `placement_generation` and atomic commit.
- Explicit placement required when >1 schedulable node exists.
- `least-allocated` policy with deterministic tie-break.
- Anti-affinity groups evaluated before journaling.
- Capacity projection in the BFF and CLI.

## 4. Non-goals

- HA restart placement (E12) and admission reserve.
- Live migration placement moves (E09 uses this record).
- Bin-packing beyond least-allocated.
- Capacity-based overcommit policy changes.

## 5. Dependencies

- E00. Consumes E01's inventory transport once it lands, but can land its
  schema and refusal logic against recorded inventory.

## 6. Design

Inventory is advisory except for the fields that gate placement: storage
classes, network capabilities, `authority_mode`, and endpoint fields. A node
that is `Degraded`, `Draining`, `Maintenance`, `Failed`, or `Unreachable` is
never a placement target, regardless of free capacity.

Placement is a single durable row per VM, committed in the same transaction as
the operation journal entry. `expected_placement_generation` fences
concurrent moves; a stale caller re-reads and retries with a new
`operation_id`.

### Files and crates

- `crates/chv-controlplane-types/src/domain.rs` (inventory, placement types)
- `crates/chv-controlplane-store/src/**` (placement + inventory queries)
- `crates/chv-controlplane-service/src/orchestrator.rs` (placement decision)
- `crates/chv-webui-bff/src/handlers/nodes.rs`,
  `crates/chv-webui-bff/src/handlers/overview.rs`
- `cmd/chvctl/src/**` (inventory, placement flags)
- `proto/controlplane/control-plane-node.proto` (`NodeInventory`)
- `proposed: cmd/chv-controlplane/migrations/<next-free>_inventory_and_placement.sql`

## 7. Work breakdown

1. Inventory columns/tables + upsert from reports.
2. Placement record + generation + atomic commit path.
3. Explicit-placement requirement and `INVALID_ARGUMENT` refusal.
4. `least-allocated` selection with tie-break by `node_id`.
5. Anti-affinity evaluation before journaling.
6. BFF/CLI projection of capacity and placement.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `PLACEMENT_UNSATISFIABLE` | No node meets explicit or derived constraints | `ResourceExhausted`, 409 |
| `NODE_NOT_SCHEDULABLE` | Target not `TenantReady` or paused | `FailedPrecondition`, 409 |
| `STALE_GENERATION` | Placement generation behind expected | `FailedPrecondition`, 409 |
| `ANTI_AFFINITY_VIOLATION` | Requested node already hosts a group member | `Conflict`, 409 |
| `INVENTORY_STALE` | Inventory older than the freshness bound | `FailedPrecondition`, 409 |

`PLACEMENT_UNSATISFIABLE` and `ANTI_AFFINITY_VIOLATION` are pre-journal
refusals: no operation row is created, so there is nothing to retry.

## 9. Tests and evidence

- Unit: tie-break determinism, freshness degradation, anti-affinity, stale
  generation, single-node implicit placement.
- Integration: omit `node_id` on a 3-node cluster → `INVALID_ARGUMENT`; place
  explicitly; concurrent placement with one stale generation → exactly one
  commit.
- 3-node lane: fill a node, assert least-allocated picks the right target.
- 5-node lane: anti-affinity across five nodes and a node losing schedulability
  mid-flight.
- Evidence (proposed): `docs/evidence/cluster-1.0/E05-inventory-placement.md`.

## 10. Risks and rollback

- Risk: two placement rows for one VM. Mitigation: unique constraint plus
  transactional commit; tested under concurrency.
- Risk: stale inventory drives a bad placement. Mitigation: freshness bound
  and binding-field checks; refusal over best-guess.
- Rollback: disable `cluster.enabled`; placement columns are additive.

## 11. References

- `docs/specs/adr/030-cluster-topology-and-control-plane-availability.md`
- `docs/specs/contracts/chv-cluster-api-v1.md` (§3.6, §4, §5)
- `docs/specs/cluster/cluster-control-plane-spec.md`
- `docs/specs/contracts/chv-cluster-compatibility-matrix-v1.md` (§3.3)

**No capability claim.** Explicit placement and least-allocated are not a
general scheduler; do not advertise bin-packing, overcommit, or HA placement.
