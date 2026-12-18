# ADR-034 — HA-Lite: Fencing and Failure Recovery

## Status

Superseded by [ADR-051](051-active-passive-control-plane-replication.md)
(2026-12-18). Retained for history; do not implement the host-fencing/VM-restart
direction in this ADR. The replacement is active-passive replication of the
control-plane SQLite database with manual fenced promotion (E14). ADR-030
membership/liveness/identity invariants and ADR-031/ADR-033 live-migration
ownership/volume-lease invariants remain in force where ADR-051 does not amend
them.

Original status: Proposed — 2026-12-08. Drafted for the `cluster-1.0` program
([brief](../../plans/2026-12-08-chv-cluster-program-brief.md) D6) and its
timeline ([transition plan](../../plans/2026-11-02-multihost-and-volvisor-transition.md)).

Relationship to existing decisions (historical):

- **Depends on** [ADR-031](031-shared-storage-migration-substrate.md) (shared
  volumes + single-writer lease) and [ADR-033](033-live-migration-shared-storage.md)
  (the cutover ordering this ADR reuses). It ships **after** both.
- **Consumes** [ADR-030](030-cluster-topology-and-control-plane-availability.md)
  membership (`suspect`/`unreachable`), quorum, and `cluster_epoch`. It does
  not change membership semantics.
- **Consumes** [ADR-032](032-cluster-network-vlan-model.md) network facts for
  replacement placement.
- **Upholds** [ADR-011](011-single-node-controlplane.md): the control plane
  remains a single active instance (now amended by ADR-051 for one passive,
  non-serving replica). This ADR was host HA, not control-plane HA; it is
  superseded as CHV's proposed HA solution by ADR-051.
- **Extends** [ADR-006](006-partition-policy.md): the partition policy stays in
  force on every node; HA never lets a partitioned node start new work.
- **Does not amend** ADR-004, ADR-012, ADR-021, ADR-028, or ADR-029.

Canonical timers, quorum, and the single ownership model live in
[`2026-12-08-cluster-canonical-decisions.md`](../../plans/2026-12-08-cluster-canonical-decisions.md)
(D-CL3, D-CL4, D-CL10).

Capability tier: **design-only**. No IPMI/Redfish client, HA controller, or
anti-affinity scheduler exists in the tree today; nothing here is claimed until
the Qualification gates pass.

## Context

### 1. What "HA-lite" means, and what it does not

The program brief is explicit: after live migration and shared storage, the
cluster may offer **single-host failure recovery**, not continuous
availability. A failed host's VMs are cold-restarted on survivors; they are not
kept running through the failure. In-memory state is lost, the guest sees a
power loss, and the filesystem may need recovery. The product must say this
plainly instead of implying fault tolerance.

"HA-lite" therefore means: detect a host failure; **fence** it so it cannot
write shared volumes; steal the volume leases; admission-check the survivors;
cold-start the VMs; and report which recovered and which did not. It does
**not** mean zero downtime, no data loss, transparent failover, control-plane
HA, or storage HA.

### 2. The failure this must prevent

Shared NFS storage has no SCSI persistent reservation and no reliable
distributed lock (ADR-031 §5.1). If a host is merely unreachable, it may still
be alive and writing. Starting its VMs elsewhere would produce **two writers on
one raw disk** — silent corruption. Every HA design that skips fencing is
therefore unsafe here, regardless of how long the heartbeat has been missing.

The only defensible sequence is: **confirmed power-off, then lease steal, then
restart**. If power-off cannot be confirmed, the correct outcome is no
failover.

### 3. What exists in the tree

- Membership/liveness are introduced by ADR-030; today only
  `node_observed_state.last_seen_at` exists, with a 30 s bound consumed by
  migration preflight (`crates/chv-controlplane-service/src/migration.rs:504,530-579`).
- `DrainNode` records intent and does not evacuate
  (`crates/chv-controlplane-service/src/lifecycle.rs:1611-1652`);
  `ResumeNodeScheduling` is the cordon switch (`lifecycle.rs:1570-1609`).
- Node labels exist (`crates/chv-controlplane-store/src/nodes.rs:93,419,886`),
  but there is no anti-affinity concept and no scheduler constraint beyond
  state/scheduling-paused checks.
- There is **no IPMI or Redfish client anywhere in `crates/`**. The only
  "watchdog" is the guest boot-liveness watchdog
  (`crates/chv-config/src/lib.rs:888-953`), unrelated to host fencing.
- The migration reaper (`crates/chv-controlplane-service/src/migration_reaper.rs`)
  is the existing recovery loop; HA reuses its journaling/ambiguity
  discipline rather than adding a second unsupervised loop.
- There is no VM ownership epoch; ownership is implied by `vm_desired_state`
  plus the agent's runtime. HA needs an explicit epoch so a resurrected host
  cannot reclaim a VM.

### 4. Constraints

- The control plane is a single SQLite writer (ADR-011); HA decisions are made
  there, journaled there, and nowhere else.
- Fencing must work when the host is down, so it must use an out-of-band path
  (BMC on a management network), not the host's own agent.
- Quorum is required for destructive decisions (ADR-030 §4). Fencing and lease
  steal are destructive.
- A node without a working fence provider cannot be HA-protected; the product
  must refuse to pretend otherwise.

## Decision

### 1. Eligibility

A node is **HA-eligible** only if all hold:

1. `ha.enabled = true` for the cluster and the node is a voting member.
2. A fence provider is configured for the node: IPMI 2.0 or Redfish, with a
   secret reference (never an inline credential), a BMC address on the
   management network, and a validated credential.
3. The fence provider passed a **read-only self-test** at enrollment and within
   the last inventory window: reachable, authenticated, and able to report
   chassis power state.
4. The node's volumes are all on the shared `nfs` class (ADR-031).
5. The node is in the N-1 compatibility matrix (ADR-035).

If any condition fails, the node is **not HA-eligible**. VMs placed on it are
explicitly unprotected; the UI, CLI, and `chvctl cluster status` MUST show
`ha: unavailable` with the reason. A cluster with no HA-eligible nodes still
runs; it simply has no HA claim.

**No fencing provider means HA is refused**, not degraded silently. There is
no "best effort" failover.

### 2. Failure detection

HA consumes ADR-030's liveness, using the **single failure timeline in D-CL3**:

- `suspect` (15 s) — candidate for investigation, never a failover trigger.
- `unreachable` (30 s) — the earliest point HA may begin.
- `t_fence_eligible` (60 s) — `unreachable` plus the 30 s grace. Fencing may
  start only after this bound; no document may restate a different multiple.
- A node that is `cordoned`, `maintenance`, or `draining` is not a failure.
  Drain evacuation is ADR-035, not HA.
- A node whose agent is unreachable but whose BMC reports `power on` is **not**
  a failure until the fence either succeeds or the operator intervenes.

Detection is necessary but never sufficient. No VM restart happens on
detection alone.

### 3. Fencing

Fencing is a hard power-off, confirmed:

1. The controller checks quorum — a **majority of the configured voters that are
   reachable**, D-CL4. A 2–2 partition has no quorum; no fence, no failover.
2. It calls the node's fence provider: IPMI `chassis power off`, or Redfish
   `ComputerSystem.Reset` with `ResetType: ForceOff`.
3. It polls chassis power state until `off`, with a bounded timeout
   (default 120 s), retrying the power-off a bounded number of times.
4. Only a confirmed `off` is a successful fence. `unknown`, `on`, timeout, or
   an authentication/reachability error is a **failed fence**.
5. A failed fence stops the recovery for that node. Leases are not stolen, VMs
   are not restarted, and the condition is surfaced as
   `FenceFailed` with the provider's error. The operator may fence manually by
   physically verifying power-off and running
   `chvctl fence node --confirm --evidence <text>`; the command records the
   operator identity, reason, and the evidence (BMC reading, PDU state, or
   physical verification). A host MUST NOT attest its own fence, and an
   attestation that leaves the old host potentially running is not a fence:
   if power-off cannot be confirmed, HA is refused and the operator may only
   use an explicit, labelled `--no-guarantee` recovery that is outside every
   no-double-write claim.

`reset` is not an acceptable fence: a reset host can boot and write again.
Power-off is the only automatic fence. The controller MUST NOT power-cycle a
host to "try again" while its VMs are considered recoverable.

Fencing must use a path that does not depend on the failed host: the BMC
network, reachable from the control plane. If the control plane cannot reach
the BMC, there is no automatic failover.

### 4. Lease steal and ownership epoch

After a confirmed fence (D-CL10):

1. Every volume lease held by the fenced node is stolen explicitly at epoch
   **`E+1`**, with a recorded reason (`ha-fence`), the fence evidence id, and
   the operator/controller identity. ADR-031 rule 5 ("steal only after a
   confirmed fence") is satisfied by this step and by nothing else.
2. The VM's ownership row (`vm_ownership.placement_epoch`) is incremented, and
   a start on a survivor requires `placement_epoch + 1`.
3. **The placement bump and every volume epoch bump are committed in one CP
   transaction** with the recovery operation. There is no second per-VM HA
   lease with independent semantics (D-CL10). A CP crash between fence and
   transaction leaves the VM unowned and stopped; recovery re-runs the same
   idempotent transaction.
4. The fenced node's agent, if it ever returns, presents its old
   `placement_epoch` and lease epoch. The control plane and the lease record
   both refuse it: it may not write volumes and may not claim the VM. This is
   the second line of defence behind the fence. An agent that has lost
   authority MUST also pause its VMs (D-CL1), so a partially reachable old host
   cannot keep writing even if the fence was mis-scoped.

Lease steal is never automatic on expiry alone (ADR-031 §5). Expiry plus a
failed fence is still a failed fence.

### 5. Admission control and anti-affinity

Before starting recovered VMs, the controller computes a placement plan:

1. **Capacity** — survivors report allocatable CPU/memory and a configured
   `ha_reserve` (N+1 headroom). A VM fits only if its full configured memory
   and vCPU fit within allocatable minus reserve. Shared disk does not
   constrain placement (ADR-031 checks capacity).
2. **Anti-affinity** — two VMs in one `anti_affinity_group` MUST NOT run on the
   same host, during placement or recovery. If the group cannot be satisfied,
   its remaining VMs are **not** started and are reported as
   `BlockedAntiAffinity`, never silently co-located.
3. **Network** — the survivor must be `NetworkReady` for every VM network, in
   the same VLAN/subnet/MTU (ADR-032).
4. **Version** — the survivor must be in the N-1 matrix (ADR-035).
5. **Priority** — `ha_priority` (default `normal`) orders starts when capacity
   is short (`critical` before `normal`); every skipped VM is recorded with a
   reason, and policy is never oversubscribed.

The plan is computed and journaled **before** the first start. There is no
"start and see if it fits" loop, because partial starts under anti-affinity
produce the co-location the constraint forbids. If no plan can start a VM, the
operation completes as `PartiallyRecovered`/`Failed` with per-VM reasons.

### 6. Recovery sequence

For one fenced node:

1. Quorum check.
2. Fence and confirm `off`.
3. Steal leases at `E+1`; bump `placement_epoch` per VM.
4. Compute and journal the placement plan (§5).
5. For each VM in order: create the VM on the survivor with the shared disk,
   start it, wait for the agent to report running, verify the guest network
   (tap up, GARP, ping probe where configured).
6. Mark the VM `Recovered` or `Failed(reason)`; record the recovery operation.
7. Leave the fenced node in `unreachable`/`fenced` state but **do not remove
   it**. Removal is a separate operator action (ADR-030 §7) after the hardware
   is repaired.

The fenced node's `membership_state` remains `unreachable` (or a dedicated
`fenced` sub-state) so quorum accounting and audit are correct. It does not
vote while fenced.

### 7. Split-brain and double-write prevention

| Scenario | Behaviour |
|---|---|
| Host A unreachable, BMC reachable, fence succeeds | A is powered off; leases stolen; VMs start on survivors. A cannot write if powered on later (stale epoch). |
| Host A unreachable, BMC unreachable | No fence, no steal, no restart. A's VMs keep running per ADR-006; survivors do not start them. Alert `FenceUnreachable`. |
| Network partition splits A from the CP, BMC on the CP side | Same as row 1: fence A, restart. A is off, so there is no second writer. |
| Network partition splits A from the CP, BMC on A's side | No fence, no restart. The CP cannot prove A is down; correctness wins over availability. |
| Two survivors both think they should host a VM | Single CP computes one plan; `placement_epoch` + lease epoch make a second start refuse. |
| CP itself fails mid-recovery | Recovery is journaled; restart reconciliation resumes or aborts per the recorded step. It MUST NOT start a VM twice. |
| Operator powers A back on after a fence | A's agent presents stale `placement_epoch`/lease epoch; writes and VM claims are refused; A must be re-admitted (ADR-030) before it can run anything. |
| Quorum lost | No fence, no steal, no restart. Operations are denied (ADR-030 §4). |

Two rules are absolute: **no confirmed fence, no restart**; **no epoch bump,
no write**.

### 8. What HA does not protect

- **Control-plane failure.** CP HA is out of scope (ADR-030 §8). If the CP is
  down, no automatic failover happens; cold-standby restore is the mechanism.
- **Storage failure.** An NFS server outage affects source and survivors
  equally. HA cannot restart a VM whose disk is unavailable.
- **Network failure** that also removes the BMC path.
- **Simultaneous multi-host failure** that loses quorum.
- **Data in memory.** Recovery is a cold boot; in-memory state is lost.
- **Guest-level corruption** from the power loss; the guest may need `fsck`.
- **VMs on non-shared storage, NAT networks, SR-IOV, or without a fence
  provider.** They are explicitly unprotected.

### 9. RPO and RTO

- **RPO:** no committed disk write is lost, because writes are synchronous to
  the shared export and the old host is fenced before restart. In-memory and
  unflushed guest state is lost; the guest's own journaling decides what that
  means. This is not zero RPO at the application level.
- **RTO:** measured from failure detection to `Recovered`, including
  `failure_grace` + fence confirmation + admission + boot + guest boot. It is
  recorded per VM and per recovery, and published as a measured distribution,
  not a promise.
- The UI and release notes MUST state both, with the measured numbers from the
  qualification lane.

### 10. Manual mode

Every automatic step has a manual equivalent:

- `chvctl fence node <id> --confirm` — records operator identity, reason, and
  the physical verification; then permits lease steal and recovery.
- `chvctl ha recover <node-id> --plan-only` — computes and shows the placement
  plan without starting anything.
- `chvctl ha recover <node-id> --vm <vm-id>` — starts one VM from a journaled
  plan.

Manual fencing is the documented path when the BMC is unreachable but the
operator has physically confirmed the host is off. It is audited and is not a
way to skip the fence.

### 11. Control-plane authority

HA decisions are made only by the single active control plane. Agents never
decide to start a peer's VM, never steal a lease, and never fence a peer. An
agent that cannot reach the CP keeps its VMs running and denies new work
(ADR-006). This preserves ADR-011's single-writer model and avoids a second,
agent-side consensus problem.

## Consequences

### Positive

- A defensible single-host failure story on shared storage, with the
  double-write hazard closed by fencing rather than by hope.
- Reuses membership, quorum, leases, migration cutover ordering, and the
  reaper's journaling discipline.
- Truthful reporting: which VMs recovered, which did not, and why.
- Anti-affinity and admission control prevent recovery from creating a worse
  failure (co-location or oversubscription).
- Manual mode gives operators a path when automation cannot prove safety.

### Negative

- Requires BMC/IPMI/Redfish on every HA-eligible host — infrastructure the
  target site may not have.
- Cold restart means real downtime and possible guest filesystem recovery.
- `ha_reserve` reduces usable capacity in normal operation.
- A BMC/management-network outage disables HA even when the hosts are fine.
- More state (`placement_epoch`, fence evidence, recovery journal) and more
  operator procedure.
- Fencing a host is destructive to everything on it, including VMs that might
  have been recoverable.

### Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Fence reports success but host is still writing | Low | Critical (corruption) | Confirm chassis `off`, not just command accepted; epoch refusal as second line; qualification test |
| No fence provider, operator assumes HA | Medium | Critical | HA-eligible flag per node; UI/CLI says `unavailable`; no silent best-effort |
| BMC on the same partitioned network | Medium | High (no recovery) | Document the out-of-band requirement; preflight checks BMC reachability independently; alert |
| Anti-affinity violated during recovery | Medium | High (correlated failure) | Journaled plan; group fails closed; never co-locate |
| Admission plan overcommits memory | Medium | High (OOM/instability) | `ha_reserve` + configured memory, not ballooned memory; plan journaled before start |
| CP crash mid-recovery starts a VM twice | Low | Critical | Journaled steps + `placement_epoch` + lease epoch; single plan; reconciliation tests |
| `ha_reserve` ignored in normal placement | Medium | High (no room at failure) | Scheduler treats reserve as unavailable; alert when reserve is encroached |
| Fencing a host that was only network-isolated | Medium | Medium (unnecessary outage) | `failure_grace`; operator override to wait; manual mode; document the trade-off |
| NFS outage looks like host failure | Low | High | Storage health is a separate signal; HA refuses when the export is unhealthy |

## Alternatives considered

| Alternative | Why rejected |
|---|---|
| Lease-timeout auto-steal without fencing | The exact double-write path this ADR exists to prevent; NFS has no reliable lock to make it safe. |
| Watchdog-only fencing (guest/host watchdog) | A watchdog resets the host, which can boot and write again; it is not a confirmed power-off and cannot be verified remotely. |
| SCSI persistent reservations / PR via iSCSI | Requires block storage; ADR-031 is file-based NFS, and iSCSI is unqualified. |
| Shared-disk cluster filesystem (GFS2/OCFS2) | Not qualified, adds cluster locking and fencing of its own; overkill for the profile. |
| Control-plane HA as the availability story | Out of scope (ADR-030 §8) and does not protect VMs when a host dies. |
| Manual-only failover | Safe but operationally unacceptable at 3 a.m.; automatic with confirmation plus a manual path is the better balance. |
| Best-effort failover when fencing is unavailable | Consistently produces corruption in the one scenario it is needed; refused. |
| Kubernetes/VirtualMachineInstance-style controllers | Adds a platform dependency and a second control plane; ADR-011 keeps one active CP. |

## Implementation plan

Mapped to the program waves (brief §6). HA is Wave 7, after Waves 4–5.

**Wave 0 — Model and capability**

- Proposed migration (next free number): `nodes.ha_eligible`,
  `nodes.fence_provider` (kind, address, secret ref), `vms.ha_priority`,
  `vms.anti_affinity_group`, `vms.placement_epoch`, `recovery_operations` +
  `recovery_steps` journal.
- Config: `ha.enabled` (default `false`), `ha.failure_grace`, `ha.reserve` per
  host, fence timeouts/retries. Fail closed: a voting member with `ha.enabled`
  and no fence provider is not HA-eligible.
- BMC credentials use the existing secret-ref mechanism, never inline.

**Wave 2 — Membership and quorum hooks**

- HA consumes ADR-030 `unreachable` + quorum; no new liveness source.
- `fenced` sub-state and audit records.

**Wave 4 — Fence provider (new crate)**

- Proposed `crates/chv-fence/`: `IpmiFenceProvider` and `RedfishFenceProvider`
  behind a `FenceProvider` trait (`power_status`, `force_off`, `identify`),
  with a read-only self-test at enrollment. Errors map to typed `FenceError`
  (`Unreachable`, `Auth`, `UnknownState`, `Timeout`), never to success.

**Wave 5 — Lease and placement epoch**

- Lease steal path in ADR-031's lease module, gated on a fence evidence id.
- `placement_epoch` increment in the same transaction as the recovery record.

**Wave 6 — Admission and anti-affinity**

- Scheduler honors `ha_reserve`, `anti_affinity_group`, network readiness, and
  version compatibility. Plan computation is pure and unit-testable; the plan
  is journaled before any start.

**Wave 7 — HA controller**

- Proposed `crates/chv-controlplane-service/src/ha.rs` (or `ha/`): a supervised
  loop reusing the migration reaper's `run(shutdown_rx)` shape and
  journaling/ambiguity rules. Detect → quorum → fence → steal → plan → start →
  verify → report; every step persisted before the next side effect.
- `chvctl fence`, `chvctl ha recover`, `chvctl ha status`; WebUI recovery
  report with per-VM reasons.

**Wave 8 — Qualification**

- Sacrificial-host fence test, partition matrix, quorum loss, CP restart,
  anti-affinity/capacity negatives, resurrected-host epoch refusal, RTO
  measurement.

## Qualification gates

Evidence artifacts under `docs/evidence/cluster-1.0/034-ha-fencing/`.

1. **Fence and recover**: 3 hosts, 6 VMs on host A on shared NFS; power A off
   via the fence provider; confirm `off`; leases at `E+1`; all VMs cold-boot on
   survivors; guest network works; per-VM RTO recorded.
2. **No fence provider**: a node without a provider is `ha: unavailable`; a
   simulated failure produces **no** restart, no lease steal, and a clear
   alert.
3. **Fence failure**: BMC returns an error/timeout; no lease steal, no
   restart, `FenceFailed` recorded with the provider error. The manual path is
   refused without recorded power-off evidence; a self-attestation by the
   failed host MUST be rejected; `--no-guarantee` recovery is labelled and
   excluded from every no-double-write claim.
4. **BMC unreachable partition**: A unreachable, BMC unreachable from CP; no
   failover; A's VMs keep running; survivors do not start them; no double
   write (digest unchanged).
5. **BMC reachable partition**: A unreachable but BMC reachable; fence
   succeeds; recovery proceeds; A is off during the whole restart.
6. **Quorum loss**: stop enough members that quorum is lost; fence/recovery is
   refused with a quorum reason; audit records the verdict.
7. **Anti-affinity**: two VMs in one group on A; only one survivor can fit the
   group; the second is `BlockedAntiAffinity`, never co-located; report shows
   the reason.
8. **Admission control**: insufficient `ha_reserve`/memory; only the fitting
   VMs start, in priority order; the rest are reported with reasons; no
   overcommit.
9. **Resurrected host**: after a successful fence and recovery, power A back
   on (out-of-band); A's agent cannot steal leases or claim VMs (stale epochs);
   writes are refused; re-admission is required.
10. **CP restart mid-recovery**: restart the CP after fence but before starts,
    and after some starts; reconciliation resumes from the journal without
    starting any VM twice; final state is consistent.
11. **Manual mode**: `chvctl fence --confirm` and `chvctl ha recover
    --plan-only` produce the same safety properties and an audit trail.
12. **Storage outage**: NFS export unavailable; HA refuses to recover (no disk),
    reports `StorageUnavailable`, and does not fence healthy hosts.
13. **RTO publication**: measured detect→recovered distribution across at
    least 10 recoveries, published with the release notes; no "zero downtime"
    language.
14. **Active-I/O fence**: the fenced host is writing continuously; after
    power-off and recovery, the guest filesystem passes `fsck` and the volume
    digest matches the survivor's post-recovery state. No write from the old
    host appears after the fence timestamp.
15. **Epoch atomicity**: kill the CP between fence confirmation and the
    ownership transaction; on restart there is no VM that is both started on a
    survivor and writable by the old host. `placement_epoch` and every volume
    epoch are either all advanced or all unchanged.
16. **Even cluster**: 4 voters, 2 reachable → `NoQuorum`, no fence, no
    failover; 3 reachable → recovery proceeds. No tie-break path exists.

## Related documents

- [ADR-030 — Cluster Topology and Control-Plane Availability](030-cluster-topology-and-control-plane-availability.md); [ADR-031 — Shared-Storage Migration Substrate](031-shared-storage-migration-substrate.md)
- [ADR-032 — Cluster Network and VLAN Model](032-cluster-network-vlan-model.md); [ADR-033 — Live Migration on Shared Storage](033-live-migration-shared-storage.md)
- [ADR-035 — Rolling Upgrade and Cluster Compatibility](035-rolling-upgrade-and-cluster-compatibility.md);
  [ADR-036 — Backup and Restore Architecture](036-backup-and-restore-architecture.md)
- [ADR-006 — Partition and Autonomy Policy](006-partition-policy.md);
  [ADR-011 — Single-Node Control Plane with SQLite](011-single-node-controlplane.md)
- [`../../plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §4 D6, §6 Wave 7
- [`../../DEPLOYMENT-ARCHITECTURE.md`](../../DEPLOYMENT-ARCHITECTURE.md) §7, §8
- `crates/chv-controlplane-service/src/migration_reaper.rs` (journaling,
  ambiguity, supervised loop shape)
- `crates/chv-controlplane-service/src/lifecycle.rs` (`DrainNode`,
  `ResumeNodeScheduling`)
- `crates/chv-controlplane-store/src/nodes.rs` (node labels, drain intent)
- `crates/chv-config/src/lib.rs:888-953` (guest watchdog — **not** host fencing)
- `docs/specs/cluster/ha-failover-spec.md` (specification, same program)
