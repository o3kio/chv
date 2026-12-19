---
title: "E12 — HA-lite: quorum, lease, fencing, restart"
labels:
  - p2
  - pre-production
program: cluster-1.0
wave: 7
depends_on:
  - E07
  - E09
  - E11
---

> **Status: SUPERSEDED by ADR-051 / E14 (2026-12-18).** Retained for history; do not implement. The replacement is active-passive SQLite control-plane replication with manual fenced promotion.

## 1. Summary

Deliver HA-lite for shared-storage VMs: quorum evaluation, the unified per-VM
ownership/placement epoch with storage-lease advancement, out-of-band fencing,
restart ordering with admission control and anti-affinity, and the audited
operator override path.

## 2. Goal

Killing a host with HA-protected VMs results in fenced-then-restarted VMs on
survivors within RTO, with no double-writes and no split brain, repeated 20×.

## 3. Scope

- HA group policy: enabled, priority, anti-affinity, restart order, max
  restarts, admission reserve.
- Quorum for HA decisions (D-CL4: fixed configured denominator, majority,
  administrative state orthogonal, ≥3 voters).
- One ownership model: `vm_ownership.placement_epoch` plus every volume lease
  epoch advanced in a single CP transaction after a confirmed fence (D-CL10);
  there is no second HA lease.
- IPMI and Redfish fencing providers with confirmed power-off evidence.
- Admission control and anti-affinity across the restart set.
- Operator override with mandatory reason and recorded evidence; no
  self-attestation.
- Audit and metrics for every decision.

## 4. Non-goals

- Former non-goal: control-plane HA. ADR-051 now defines active-passive CP replication with manual fenced promotion; automatic CP failover remains a non-goal. This epic's HA-lite host-fencing/VM-restart direction is superseded by ADR-051/E14.
- Application health checks and guest-level restart policy.
- Multi-site DR, cross-cluster failover, witness-based quorum.
- Watchdog/self-fence as a supported provider or as fence confirmation.
- A second, HA-only VM lease.

## 5. Dependencies

- E07 (shared storage + lease), E09 (restart uses the migration/placement
  machinery), E11 (backup protects the data HA restarts onto).

## 6. Design

> no fencing = no HA.

A VM has exactly one ownership record, `vm_ownership`, carrying
`placement_epoch`. A higher epoch supersedes a lower one. A missed renewal only
makes the record *eligible*; takeover requires a confirmed fence. `fenced`
means the provider confirmed the node is hard powered off (BMC/PDU) or an
operator physically verified it with recorded evidence; `failed` and `unknown`
both stop the restart. A host never attests its own fence.

There is no separate HA lease. After a confirmed fence, one CP transaction
advances `placement_epoch` **and** every volume lease epoch for the VM; neither
may advance alone (D-CL10). This is the single control that prevents two
writers, and it replaces the older "HA lease then NFS lease" ordering.

Quorum follows D-CL4: `floor(V/2)+1` over the fixed enrolled, non-removed voter
count, counting only voters whose heartbeat is at most `t_unreachable` old.
Even clusters are allowed (4 → 3); a 2–2 partition does not fail over; a
2-node cluster refuses HA at enable time because it has fewer than 3 voters.
Timers are D-CL3 (heartbeat 5 s, suspect 15 s, unreachable 30 s, fence-eligible
60 s) and MUST NOT be restated with different values.

### Files and crates

- `proposed: crates/chv-controlplane-service/src/ha/` (coordinator, quorum,
  admission, restart ordering)
- `proposed: crates/chv-ha-fencing/` (IPMI/Redfish providers, redaction)
- `crates/chv-controlplane-service/src/orchestrator.rs` (restart dispatch)
- `crates/chv-agent-core/src/agent_server.rs` (lease enforcement, start
  refusal)
- `crates/chv-webui-bff/src/handlers/operations.rs` (override, status)
- `cmd/chvctl/src/**`
- `proposed: cmd/chv-controlplane/migrations/<next-free>_ha_leases_and_groups.sql`

## 7. Work breakdown

1. HA group + `vm_ownership`/`volume_lease` tables, CP-allocated epochs.
2. Quorum evaluator per D-CL4 (even allowed; 2-node HA refused).
3. Fencing providers with secret refs, confirmation rules, and redaction.
4. Failure detection (D-CL3 timers) → quorum → fence → unified epoch
   transaction → restart.
5. Admission reserve and anti-affinity across the restart set.
6. Operator override API with audit and evidence, no self-attestation.
7. Agent-side ownership/lease refusal on start/resume.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `HA_WITHOUT_FENCING` | HA requested without a working provider | `InvalidArgument`/`Conflict`, 409 |
| `QUORUM_LOST` | No quorum for the decision | `FailedPrecondition`, 409 |
| `FENCE_FAILED` | Provider reachable but no confirmation | `Unavailable`, 503 |
| `FENCE_UNKNOWN` | Fence outcome ambiguous | `Conflict`, 409 |
| `HA_FENCE_UNCONFIRMED` | Restart requested without a confirmed fence | `FailedPrecondition`, 409 |
| `LEASE_CONFLICT` | Live lease with equal/higher epoch | `Conflict`, 409 |
| `INSUFFICIENT_CAPACITY` | Survivors cannot hold the restart set | `ResourceExhausted`, 409 |
| `ANTI_AFFINITY_UNSATISFIABLE` | Restart set violates the group | `Conflict`, 409 |

`HA_WITHOUT_FENCING` is raised before any lease or restart is journaled.
`FENCE_FAILED`/`FENCE_UNKNOWN` MUST NOT be downgraded to a warning.

## 9. Tests and evidence

- Unit: epoch ordering, quorum arithmetic (including even cluster and 2–2),
  admission math, anti-affinity, fence result handling, restart ordering.
- Integration: fence timeout → no restart; duplicate restart for one epoch →
  no-op; agent with a non-owned lease refuses to start; ownership epoch and
  volume epochs advance in one transaction with no window where only one has.
- Integration: a self-attestation or `--no-guarantee` path never satisfies the
  fence gate; the restart is refused with `HA_FENCE_UNCONFIRMED`.
- 3-node lane: kill a host 20×; VMs restart within RTO; no double-write; no
  split brain; admission respected.
- 5-node lane: two simultaneous failures within capacity; override path
  exercised and audited; the single ownership/lease transaction and the
  storage lease are both verified.
- 4-node lane: a 2–2 partition does not fail over (`QUORUM_LOST`); a 3–1
  partition does.
- Evidence (proposed): `docs/evidence/cluster-1.0/E12-ha-failover.md` with 20-run matrix,
  fence transcripts, RTO distribution, and the override audit row.

## 10. Risks and rollback

- Risk: fencing credentials leak. Mitigation: secret refs, redaction, CP-only
  invocation, audit per call.
- Risk: fence succeeds but restart is dispatched twice. Mitigation: epoch
  idempotency keyed by `(vm_id, placement_epoch)` and one transaction.
- Risk: a fenced node returns and resumes. Mitigation: agent checks the
  ownership record and volume lease before start; tested.
- Rollback: disable `ha.enabled`; ownership records remain but no automatic
  restart, and the UI must show protected VMs as unprotected.

## 11. References

- `docs/specs/adr/034-ha-fencing-and-failure-recovery.md`
- `docs/specs/adr/011-*` (single active writer, amended by ADR-051)
- `docs/specs/adr/051-active-passive-control-plane-replication.md` (supersedes this epic)
- `docs/plans/epics/cluster-1.0/E14-control-plane-replication.md` (replacement epic)
- `docs/specs/cluster/ha-failover-spec.md`
- `docs/specs/contracts/chv-ha-policy-v1.md` (§3–§6)
- `docs/specs/contracts/chv-cluster-storage-profile-v1.md` (§4 lease/epoch)

**No capability claim.** Without the 20× kill test there is no HA claim; the UI
must not show an "HA protected" badge before E13 signs off.
