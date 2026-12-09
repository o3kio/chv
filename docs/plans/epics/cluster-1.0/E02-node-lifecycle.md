---
title: "E02 — Node lifecycle and operability (P2)"
labels:
  - p1
  - pre-production
program: cluster-1.0
wave: 2
depends_on:
  - E01
---

## 1. Summary

Deliver the node lifecycle operators actually use: explicit placement, drain,
maintenance, removal, health surfacing, and console routing — ADR-029 P2.1–P2.8.
This epic turns a connected transport into an operable fleet without yet
adding migrations or HA.

## 2. Goal

An operator can enroll three nodes, place a VM explicitly, drain a node with a
clear refusal when it still holds local-storage workloads, enter maintenance,
and remove a node with a durable tombstone and audit trail.

## 3. Scope

- Explicit `node_id` placement; no implicit "newest node" default on a
  multi-node cluster.
- Drain with `allow_workload_stop` and a typed refusal when blocked.
- Maintenance entry/exit and scheduling pause/resume.
- Node removal with tombstone and late-report refusal.
- Health surfacing distinct from lifecycle state.
- Console routing to the owning node (port `8444`), not to the CP.

## 4. Non-goals

- Evacuation by live migration (E09); this epic may block instead.
- Scheduling policy beyond explicit placement (least-allocated lands with E05).
- Replacement of the implemented `NodeState` vocabulary.
- Certificate lifecycle (E01).

## 5. Dependencies

- E01 (authenticated transport, endpoint generation).

## 6. Design

Drain is level-triggered: durable intent (`Draining`) plus a durable
per-VM evacuation list, re-derived after a CP restart. It is not an in-memory
loop. A local-storage VM with no migration path makes drain block unless the
operator passes `allow_workload_stop`, in which case the stop is journaled.

Removal writes a tombstone (`removed_at`, endpoint cleared) and fails owned
in-flight operations; a late inventory report for a removed node is
`NODE_NOT_FOUND`, never a resurrection.

Removal with live workloads is not a bypass. With `allow_workload_stop=true`
the CP MUST stop each VM, confirm `Stopped`, release every `volume_lease`, and
only then tombstone. An unreachable node additionally requires a **confirmed**
hard power-off through BMC/PDU and a CP-committed epoch advance; otherwise
removal is refused with `NODE_REMOVAL_UNSAFE`. Certificate revocation is a
management-plane control only and MUST NOT be presented as a data-plane fence
(ADR-030 §7, D-CL3).

### Files and crates

- `crates/chv-controlplane-types/src/domain.rs` (`NodeState`,
  `is_schedulable`)
- `crates/chv-controlplane-service/src/overlay.rs`,
  `crates/chv-controlplane-service/src/orchestrator.rs`
- `crates/chv-controlplane-service/src/lifecycle.rs`
- `crates/chv-controlplane-store/src/**` (node desired/observed state)
- `crates/chv-webui-bff/src/handlers/nodes.rs`,
  `crates/chv-webui-bff/src/handlers/maintenance.rs`,
  `crates/chv-webui-bff/src/handlers/migrations.rs`
- `cmd/chvctl/src/**` (drain, maintenance, node remove)
- `proposed: cmd/chv-controlplane/migrations/<next-free>_node_endpoint_and_removal.sql`
  (assign the next free number at implementation; `0063`/`0064` from the
  transition plan are already used)

## 7. Work breakdown

1. Placement field + `expected_placement_generation` on VM create.
2. Drain intent, evacuation list, restart-safe reconciliation.
3. Maintenance entry/exit and scheduling pause/resume.
4. Removal tombstone + late-report refusal + audit.
5. Health projection with freshness bounds.
6. Console routing via the owning node's endpoint.
7. CLI/BFF wiring and refusal messages.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `NODE_NOT_FOUND` | Unknown or tombstoned node | `NotFound`, 404 |
| `NODE_NOT_SCHEDULABLE` | Not `TenantReady`, paused, or drained | `FailedPrecondition`, 409 |
| `DRAIN_BLOCKED` | Local-storage VMs remain and `allow_workload_stop=false` | `FailedPrecondition`, 409 |
| `NODE_REMOVAL_UNSAFE` | Running VMs remain with no confirmed stop, or an unreachable node has no confirmed fence | `FailedPrecondition`, 409 |
| `STALE_GENERATION` | Placement generation behind expected | `FailedPrecondition`, 409 |
| `CONSOLE_ROUTE_UNAVAILABLE` | Owning node unreachable or address unknown | `Unavailable`, 503 |

Drain and maintenance are idempotent; `DRAIN_BLOCKED` is terminal until the
operator changes the request or the workload set.

## 9. Tests and evidence

- Unit: state-transition guards, tombstone rejection, health freshness
  degradation, generation mismatch.
- Integration: drain blocked → `allow_workload_stop` → drained; maintenance
  round-trip; removal then late inventory refused. Removal with a running VM is
  refused with `NODE_REMOVAL_UNSAFE`; the `allow_workload_stop` path confirms
  `Stopped` and releases leases before the tombstone. An unreachable node with
  no confirmed fence is refused; certificate revocation alone never satisfies
  the fence gate.
- 3-node lane: place explicitly on each node, drain one, remove one, assert
  schedulable counts and audit rows.
- 5-node lane: two concurrent drains and a CP restart mid-drain; progress is
  re-derived, not restarted.
- Evidence (proposed): `docs/evidence/cluster-1.0/E02-node-lifecycle.md`.

## 10. Risks and rollback

- Risk: drain blocks forever on local storage. Mitigation: explicit refusal,
  not a hang; the operator always has `allow_workload_stop`.
- Risk: tombstone hides a still-running agent. Mitigation: require confirmed
  stop or a confirmed hard power-off before removal; certificate revocation
  alone is not a data-plane fence. Rollback re-enrolls with a new token.
- Rollback: disabling `cluster.enabled` returns to the single-node path.

## 11. References

- `docs/specs/adr/029-multi-host-dispatch.md` (P2.1–P2.8)
- `docs/plans/2026-11-02-multihost-and-volvisor-transition.md` (Gate P2)
- `docs/specs/contracts/chv-cluster-api-v1.md` (§3.5–§3.7, §5)
- `docs/specs/cluster/cluster-control-plane-spec.md`
- `docs/specs/cluster/rolling-upgrade-spec.md` (drain interaction)

**No capability claim.** Drain that stops workloads is not evacuation; until
E09 passes, docs must say drain blocks or stops, never "migrates off".
