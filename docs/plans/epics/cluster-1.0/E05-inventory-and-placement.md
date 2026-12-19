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

- Automatic HA-lite restart placement/fencing (ADR-034/E12, superseded by
  ADR-051) and admission reserve.
- Live migration placement moves (E09 uses this record).
- Bin-packing beyond least-allocated.
- Capacity-based overcommit policy changes.

## 5. Dependencies

- E00. Consumes E01's inventory transport once it lands, but can land its
  schema and refusal logic against recorded inventory.

## 6. Design

Inventory is advisory except for the fields that gate placement: storage
classes and network capabilities. A node that is `Degraded`, `Draining`,
`Maintenance`, `Failed`, or `Unreachable` is never a placement target,
regardless of free capacity.

Placement is a single durable row per VM, committed in the same transaction as
the operation journal entry. `expected_placement_generation` fences
concurrent moves; a stale caller re-reads and retries with a new
`operation_id`.

### Files and crates

- `crates/chv-controlplane-types/src/cluster.rs` (shared freshness,
  derived-health, and schedulability vocabulary)
- `crates/chv-controlplane-store/src/placement.rs` (predicate, decision
  journal, anti-affinity, generation fencing)
- `crates/chv-webui-bff/src/handlers/vms.rs` (create-path placement)
- `crates/chv-webui-bff/src/handlers/nodes.rs` (capacity and placement
  projection)
- `cmd/chvctl/src/**` (placement flags)
- `ui/src/lib/components/vms/**` (node / auto selector)
- `cmd/chv-controlplane/migrations/0073_inventory_and_placement.sql`

## 7. Work breakdown

1. Consume recorded inventory (the existing agent-report upsert already
   persists CPU, memory, storage classes, network capabilities, labels).
2. Placement record + generation + atomic commit path.
3. Explicit-placement requirement and `INVALID_ARGUMENT` refusal.
4. `least-allocated` selection with tie-break by `node_id`.
5. Anti-affinity evaluation before journaling.
6. BFF/CLI projection of capacity and placement.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `PLACEMENT_UNSATISFIABLE` | No node meets explicit or derived constraints, including a violated anti-affinity group | `ResourceExhausted`, 409 |
| `NODE_NOT_SCHEDULABLE` | Target not `TenantReady`, paused, stale evidence/inventory, or no capacity | `FailedPrecondition`, 409 |
| `STALE_GENERATION` | Placement generation behind expected | `FailedPrecondition`, 409 |

The contract has no `INVENTORY_STALE` code and no separate create-time
anti-affinity code: stale evidence folds into `NODE_NOT_SCHEDULABLE` with a
reason string, and a violated group is `PLACEMENT_UNSATISFIABLE` (§3.6 rule 4).
`PLACEMENT_UNSATISFIABLE` is a pre-journal refusal: no operation row is
created, so there is nothing to retry.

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

- Risk: two conflicting placement commits for one VM. Mitigation: one durable
  `vms.node_id` row updated in the operation transaction, fenced by the
  `placement_generation` compare-and-set; tested under concurrency.
- Risk: stale inventory drives a bad placement. Mitigation: freshness bound
  and binding-field checks; refusal over best-guess.
- Rollback: disable `cluster.enabled`; placement columns are additive.

## 11. References

- `docs/specs/adr/030-cluster-topology-and-control-plane-availability.md`
- `docs/specs/contracts/chv-cluster-api-v1.md` (§3.6, §4, §5)
- `docs/specs/cluster/cluster-control-plane-spec.md`
- `docs/specs/contracts/chv-cluster-compatibility-matrix-v1.md` (§3.3)
- Evidence: `docs/evidence/cluster-1.0/E05-inventory-placement.md`

**No capability claim.** Explicit placement and least-allocated are not a
general scheduler; do not advertise bin-packing, overcommit, or superseded HA-lite placement.
