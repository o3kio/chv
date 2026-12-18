# HA Failover Spec (HA-lite)

**Status:** SUPERSEDED by [ADR-051](../adr/051-active-passive-control-plane-replication.md) / E14 (2026-12-18). Historical; do not implement the host-fencing/VM-restart direction. Replacement: [`control-plane-replication-spec.md`](control-plane-replication-spec.md).

Original status: Proposed — 2026-12-08
**Owner:** `chv-controlplane-service` (HA controller — Proposed module) and `chv-agent` (watchdog/self-fence hooks, restart execution)
**Authority:** historical [ADR-034](../adr/034-ha-fencing-and-failure-recovery.md) (superseded by ADR-051), [ADR-011](../adr/011-single-node-controlplane.md) as amended by ADR-051 (single active writer plus passive peer), [ADR-003](../adr/003-node-state-machine.md) (node health/partition), [ADR-029](../adr/029-multi-host-dispatch.md) (dispatch/identities)

**Program:** [`docs/plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §D6 (Wave 7).
**Contract:** proposed [`chv-ha-policy-v1`](../contracts/chv-ha-policy-v1.md).
**Depends on:** [NFS spec](nfs-shared-storage-spec.md) (lease epoch/fencing), [live-migration spec](live-migration-cluster-spec.md) (evacuation), [control-plane spec](cluster-control-plane-spec.md) (membership/health).

## 1. Purpose

Restart VMs from a failed host on surviving hosts, safely: quorum-gated,
lease-based, fenced before restart, admission-controlled. "Safe" means no
double-writes to a shared volume and no two running instances of one VM. If the
platform cannot prove the failed host is stopped, it MUST NOT restart its VMs.

## 2. Scope

- Quorum for 3- and 5-node clusters (strict majority of voting members).
- Per-VM ownership lease with epoch, stored in the CP DB and enforced by agents.
- Fencing providers IPMI and Redfish (required); watchdog documented as an
  unsupported fallback (§5.5, §9.3).
- Failure detection thresholds and the fence-then-restart sequence.
- Admission control and anti-affinity for HA pairs.
- Split-brain scenarios, resolution, and layered double-write prevention.
- State machines for HA group, ownership lease, and fence attempt.
- RTO definitions and repeated failure drills.

## 3. Non-goals

- **Control-plane availability.** The CP remains a single active writer (ADR-011
  as amended by ADR-051). This historical spec covers VMs only; CP recovery is
  active-passive SQLite replication with manual fenced promotion (ADR-051/E14),
  not VM HA-lite. A CP outage does not trigger VM failover.
- **CP replication quorum.** The historical 2-node refusal and voter quorum
  apply only to this superseded VM HA-lite route, never to a two-host
  active-passive CP pair.
- Automatic failover without a fencing provider. No fencing = HA disabled
  (fail-closed), never "best effort".
- Storage-level replication or failover (NFS availability is the NAS vendor's
  problem).
- Live migration on failure (a failed host is not a migration source).
- Multi-site / stretched-cluster quorum.
- In-guest application health checks; detection is host-level in v1.
- Restarting VMs on the failed node when it returns.
- A CP witness/arbiter service (§5.6).

## 4. Terminology

| Term | Meaning |
|---|---|
| HA group | Named VMs with a restart policy, priority, anti-affinity, fence requirement. |
| Quorum | Strict majority of configured voting members (2/3, 3/5). |
| Voting member | A node counted for quorum; storage-only nodes need not vote. |
| Ownership lease | Per-VM record granting exactly one node the right to run the VM, with an epoch. |
| Fence | Out-of-band power-off/reset via IPMI/Redfish, or a confirmed self-fence. |
| Fence epoch | The ownership-lease epoch a fence is authorized for. |
| Survivor | A node that has quorum and is not the failed node. |
| Self-fence | The node stopping its VMs and powering off/resetting on instruction or watchdog expiry. |
| Admission control | Capacity/eligibility check before a restart is placed. |

## 5. Architecture

### 5.1 Components

- **HA controller** in the CP: evaluates health, holds the quorum view, decides
  failover, drives fencing, requests restarts. It is a control loop, not a
  consensus participant; quorum is evaluated from persisted node liveness plus
  node-reported peer views.
- **Node hooks:** execute fence commands via BMC, report the outcome, execute
  restarts, self-fence on instruction/watchdog expiry.
- **Store:** `ha_groups`, `ha_members`, `vm_ownership_leases`,
  `fence_attempts`, `ha_events` (§8).

### 5.2 Why the CP is not a quorum member

The CP is a single process on one host and may itself be the failed host. If it
is down, no failover happens (documented consequence). Making the CP a quorum
member would make its loss a quorum loss; v1 avoids that and accepts "CP down =
no automatic failover".

Quorum is computed over **voting nodes**. Nodes report peer reachability in
inventory (`peer_view`, Proposed) so the CP distinguishes "node A cannot see B"
from "the CP cannot see B". If the CP sees only a minority of voters, that is a
`Partitioned` cluster state, not a failover trigger
([control-plane spec](cluster-control-plane-spec.md) §6.3).

### 5.3 Failure detection

| Stage | Rule (D-CL3) | Action |
|---|---|---|
| Suspect | 3 missed heartbeats (15 s) | Mark `suspect`; alert; no failover |
| Unreachable | 6 missed heartbeats (30 s) | Candidate; no failover yet |
| Fence eligible | `t_fence_eligible` = 60 s after last heartbeat, with quorum | Enter fence evaluation |
| Quorum loss | CP sees fewer than a majority of the configured voters | No failover; cluster `Partitioned`; alert |
| Flap | dead→alive within `ha.flap_window` (300 s) twice | Suspend HA actions for its VMs pending review |

Detection uses CP receipt time; a node with clock skew >60 s is excluded from
HA actions ([control-plane spec](cluster-control-plane-spec.md) §9.5). These
are the only timers; a local restatement of 30/60/90 s elsewhere is superseded
(D-CL3).

### 5.4 Fence-then-restart sequence

```text
detect Dead (quorum ok)
 ├─ 1. verify HA eligibility of every VM on the node
 │       (fencing configured, disks on nfs, group policy, capacity)
 ├─ 2. freeze ownership leases (state=fencing, epoch N)
 ├─ 3. issue fence to BMC (IPMI power off / Redfish Reset)
 │       timeout fence.timeout (120 s), retries ≤ 2
 ├─ 4. confirm fence: BMC power state off, or operator physical
 │       verification with recorded evidence (never self-attestation)
 ├─ 5. one CP transaction: advance vm_ownership.placement_epoch to N+1
 │       and every volume epoch for the VM; then start the VM
 ├─ 6. start the VM on the survivor; verify Running; GARP; record ha_event
 └─ 7. release old records; update placement
```

- Step 4 is mandatory; a restart without a confirmed fence is refused with
  `HA_FENCE_UNCONFIRMED`. A node self-fence acknowledgement and an operator
  attestation that the host *might* still be running are **not** confirmations.
- Step 5 is one CP transaction covering ownership and storage epochs (D-CL10);
  a crash between 4 and 5 is recovered by re-reading `fence_attempts`
  (continue or refuse). No separate NFS lease acquisition may precede it.
- If step 6 fails the VM is `Failed`; v1 does not try another survivor
  automatically (the operator re-runs).

### 5.5 Fencing providers

| Provider | Protocol | Credential | Notes |
|---|---|---|---|
| `ipmi` | IPMI 2.0 over LAN | per-node username/password in the encrypted store | power off/reset/status |
| `redfish` | HTTPS Redfish `ComputerSystem.Reset` | per-node credential, TLS verified | preferred where available |
| `watchdog` | kernel watchdog + self-fence script | none | **not supported**; documented fallback only (§9.3) |
| `none` | — | — | HA disabled for the node |

Credentials are per node, never shared, encrypted with the existing key
(`/etc/chv/encryption.key`), never logged. A node with `fencing_provider = none`
cannot be an HA member; enabling such a group is refused
(`HA_WITHOUT_FENCING`).

### 5.6 Split-brain and quorum

| Scenario | Detection | Resolution |
|---|---|---|
| CP↔node partition only | CP sees fewer voters; peers may see each other | No failover; `Partitioned`; VMs keep running |
| Node isolated from CP and peers | Peers report it unreachable; CP has quorum of the rest | Fence + restart (normal path) |
| Node isolated from CP but peers see it | `peer_view` says alive | **No failover**; prefer a live node over a CP-only view; alert |
| Two partitions claim quorum | Impossible with strict majority of a fixed voter set; if seen, the voter set changed | Refuse all HA actions until reconciled; page |
| CP split (two CPs) | Cluster-id check ([control-plane spec](cluster-control-plane-spec.md) §9.3) | Operator-only; no HA actions from either |
| Fence succeeds on a live node | BMC power-off kills a running host | Guest crash; NFS data is safe (single writer), but this is an outage. Mitigated by conservative thresholds and peer_view |

**Double-write prevention (one ownership authority):** after a confirmed fence,
one CP transaction advances `vm_ownership.placement_epoch` **and** every volume
lease epoch for the VM (D-CL10); neither advances alone. The agent refuses to
start or resume with a stale ownership record or volume lease and reports
`OWNERSHIP_STALE`; the fence guarantees the old host cannot write; the export
witness is diagnostic corroboration, never a second authority. There is no
separate HA lease.

**Witness posture:** no witness service exists in v1. Quorum is a majority of
the fixed configured voter count, so a 2-node cluster (needing 2 of 2) has no
fault tolerance and refuses HA; HA requires at least 3 voters. Even clusters
such as 4 are allowed (majority 3), and a 2–2 partition does not fail over. The
CP is not a witness. An operator-provided arbiter is an open question, not a
hidden dependency (D-CL4).

### 5.7 Admission control

Before a restart: survivor has vCPU, memory+overhead, NFS free bytes, and the
network realization ([VLAN spec](cluster-network-vlan-spec.md) §5); anti-affinity
is satisfied; survivor is not draining/maintenance/cordoned; per-node and
per-window restart limits hold (`ha.max_restarts_per_node` default 4,
`ha.max_restarts_per_window` default 10 per 10 min). Restarts are ordered by
`ha.priority` then VM id for determinism. If no survivor fits, the VM stays
`Blocked` with `INSUFFICIENT_CAPACITY`; HA never overcommits memory silently.

### 5.8 NFS, ownership, and anti-affinity

An HA VM's disks must be on `nfs` with a single-writer lease. Restart requires
one CP transaction after a confirmed fence that advances
`vm_ownership.placement_epoch` **and** every volume lease epoch (D-CL10); the
survivor then starts. There is no separate "expire old lease, then acquire a new
one" sequence, and an unconfirmed fence makes the transaction impossible, so the
restart is refused. HA pairs are `hard` anti-affinity groups
([control-plane spec](cluster-control-plane-spec.md) §5.3); a restart that would
co-locate members is refused (`ANTI_AFFINITY_UNSATISFIABLE`). With 3 nodes and a
3-member group, a two-node failure may make restart impossible; that is an
honest capacity limit, reported not worked around.

## 6. State machines

### 6.1 HA group

```text
 Disabled ──enable (all members fenced+eligible)──► Enabled
    ▲                                                │ member ineligible
    │                                                ▼
    └────────────── operator ───────────────────  Degraded
                                                     │ all eligible again
                                                     ▼
                                                  Enabled
```

`Enabled` requires ≥3 voting nodes, healthy quorum, a fencing provider on every
member node, all HA disks on `nfs`, and no member in `maintenance`. `Degraded`
keeps running VMs but refuses new restarts until resolved, with typed reasons.

### 6.2 VM ownership lease

```text
   Free ──assign──► Held(node A, epoch N)
                       │ node A suspect
                       ▼
                  Fencing(node A, epoch N)
                       │ fence confirmed
                       ▼
                  Held(node B, epoch N+1) ──release──► Free
                       │ fence unconfirmed
                       ▼
                  Blocked(epoch N)  (operator only)
```

`Blocked` never auto-recovers; the VM stays stopped until an operator confirms
the old host dead (or repairs the BMC) and runs `ha unblock`.

### 6.3 Fence attempt

```text
 Pending ──► InProgress ──► Confirmed ──► (lease advance)
                 │ timeout/error
                 ▼
             Failed ──retry (≤2)──► InProgress
                 │ exhausted
                 ▼
             Unconfirmed ──► Blocked (no restart)
```

Every attempt records provider, target, command, start/end, result, error, and
the operator identity if manual. `Unconfirmed` is a first-class outcome, not a
timeout to ignore.

## 7. API and proto surface

Proposed (numbering in `chv-ha-policy-v1`):

| RPC / field | Purpose |
|---|---|
| `CreateHaGroup` / `UpdateHaGroup` / `DeleteHaGroup` | restart policy, priority, anti-affinity, fence requirement |
| `SetNodeFencing(node_id, provider, endpoint, credential_ref)` | configure BMC; credential goes to the encrypted store, never echoed |
| `GetHaStatus` | group state, lease holder/epoch, blocked reasons, last fence |
| `FenceNode(node_id, reason, evidence?)` | operator-initiated fence; `evidence` is a BMC/PDU reading or physical verification, never a host self-attestation |
| `HaUnblock(vm_id, reason)` | clear `Blocked` after review |
| `HaAction` events | streamed to the BFF for the UI |
| `NodeInventory.fencing_state` | `configured` \| `reachable` \| `unreachable` \| `unknown` |
| `VmOwnershipLease` | `vm_id`, `holder_node_id`, `epoch`, `state`, `fenced_at` |

`chvctl ha group create|show|enable|disable`, `chvctl ha status`,
`chvctl ha fence <node> --reason --evidence <text>`,
`chvctl ha unblock <vm> --reason`.

## 8. Data model

- `ha_groups(group_id, name, restart_policy, priority,
  anti_affinity_group_id, require_fencing, enabled, created_at)`.
- `ha_members(group_id, vm_id)`.
- `vm_ownership(vm_id PK, holder_node_id, placement_epoch, state, fenced_at,
  updated_at, last_fence_attempt_id)` — the same row as D-CL10; there is no
  separate per-VM HA lease.
- `fence_attempts(attempt_id, node_id, epoch, provider, command, started_at,
  ended_at, result, error, actor)`.
- `ha_events(event_id, vm_id, node_id, kind, detail_json, created_at)`.
- `nodes.fencing_provider`, `fencing_endpoint`, `fencing_credential_ref`
  (ciphertext reference only).

Epochs are CP-minted, monotonic per VM, and never reused. Leases are never
deleted, only advanced or released, so a stale agent can always be fenced.

## 9. Failure modes and recovery

### 9.1 Fence fails / BMC unreachable

No restart; `Blocked` + critical alert. Operator options: repair the BMC,
physically power off and record the evidence, or use an explicit
`ha force-restart --no-guarantee` that is labelled as **outside every
no-double-write and HA claim** and requires the old host to be verifiably down.
An in-band attestation from the failed host is never accepted. The NFS lease
stays held or non-stealable and the survivor cannot write until the fence is
confirmed or the volume is explicitly marked `suspect`.

### 9.2 Node returns after being fenced/restarted elsewhere

The returning node MUST NOT start its old VMs. On boot the agent reads the CP's
ownership state; every VM it used to own now has a newer epoch elsewhere, so it
reports `OWNERSHIP_STALE` and stays stopped. The CP does not auto-rebalance the
VM back.

### 9.3 Watchdog/self-fence (unsupported fallback)

A kernel watchdog can reset a hung host, but CHV cannot confirm it fired or tie
it to a lease epoch; it is an emergency operator measure, not an HA provider,
and a watchdog-only group is `Degraded`/HA-disabled.

### 9.4 Split-VM (two Running instances)

If epoch advancement races (bug or operator force), both sides may run.
Detection: two agents report Running for one VM id; the CP raises
`HA_SPLIT_VM` (critical) and refuses further actions. Resolution: stop the lower
epoch immediately; if unknown, fence both and restore from backup. Same guard as
the migration split-VM path
([live-migration spec](live-migration-cluster-spec.md) §9.3).

### 9.5 Quorum loss during failover

A fence already issued is not "un-issued". If quorum is lost mid-sequence, the
CP records `Unconfirmed` when it cannot confirm and blocks the restart. It never
restarts on a minority.

### 9.6 Storage unavailable on the survivor

Restart refused (`HA_STORAGE_UNAVAILABLE`); the VM stays `Blocked`. Retries are
bounded with backoff, then alert.

## 10. Security

- BMC credentials are high-value: encrypted at rest, readable only by the CP
  service user, redacted in logs/metrics, rotated on a schedule. A compromised
  CP can power off every host; that is inherent to fencing and belongs in the
  threat model.
- Fencing is privileged: admin role, audited, rate-limited.
  `force-restart --no-guarantee` requires an explicit operator identity,
  recorded evidence that the host is down, and a reason; it is labelled
  outside the HA guarantee.
- The fence network should be out-of-band (BMC VLAN), not the tenant network.
- TLS verification is mandatory for Redfish; a self-signed BMC cert is pinned
  per node, never globally disabled.
- HA does not weaken ADR-029 transport or identity.
- An attacker who can spoof `peer_view` could delay detection but cannot cause a
  restart without a fence; the fence is the hard gate.

## 11. Observability

| Metric (Proposed) | Type | Labels |
|---|---|---|
| `chv_ha_groups` | gauge | `state` |
| `chv_ha_node_state` | gauge | `node_id`, `state` |
| `chv_ha_quorum` | gauge | — (1 = quorate) |
| `chv_ha_fence_attempts_total` | counter | `provider`, `result` |
| `chv_ha_fence_seconds` | histogram | `provider` |
| `chv_ha_restarts_total` | counter | `result`, `reason` |
| `chv_ha_blocked_vms` | gauge | `reason` |
| `chv_ha_split_vm_total` | counter | — |

Alerts: quorum lost (page); fence unconfirmed (page); any `Blocked` VM > 15 min
(ticket); split-VM (page); restart-storm threshold.

## 12. Performance and SLO

| Objective | Target | Measurement |
|---|---|---|
| Detection | ≤ 60 s from host loss to `Dead` | CP timestamps in `ha_events` |
| Fence | ≤ 120 s p95 | `fence_attempts` start→confirmed |
| Restart | ≤ 60 s from confirmed fence to guest Running | lease advance→agent Running report |
| **Total RTO (design gate)** | **≤ 5 min p95**; publish the measured distribution (ADR-034 §9) | host-kill timestamp→guest Running, per drill |
| Zero double-writes | 100 % across drills | post-drill checksum/fsck of every affected volume; no two writers |
| Drills | 20× host kill per qualification | [qualification spec](cluster-qualification-spec.md) |

RTO excludes application boot; the 4 h business RTO in the brief includes guest
services and is an operator measure.

## 13. Rollback

`ha.enabled=false` (default) disables the controller; existing leases are
retained and running VMs continue. Disabling a group stops automatic restarts
but does not stop VMs or release leases. A failed fencing-config change is
reverted by re-setting the previous provider; credentials are versioned in the
encrypted store. Lease epochs never downgrade. Rolling back the CP binary keeps
the store and the controller resumes from persisted state
([rolling-upgrade spec](rolling-upgrade-spec.md) §5).

## 14. Qualification

1. 3- and 5-node lanes: kill a host with running HA VMs 20×; fence confirmed,
   restarts within RTO, no double-writes (checksum every NFS volume), admission
   respected.
2. Fence failure: make the BMC unreachable; assert no restart, `Blocked`, alert,
   and the operator path.
3. Partition matrix: CP-only partition, node-only partition, peer_view
   disagreement, quorum loss; assert no failover where the node is alive.
4. Anti-affinity: 3 nodes, 2-member hard group; kill one node; both VMs do not
   land on one survivor.
5. Returning node: after failover, boot the old node; it does not start its old
   VMs and reports `OWNERSHIP_STALE`.
6. Split-VM drill: force two Running instances; assert detection, no automatic
   repair, and the documented recovery.
7. Clock skew 5 min: assert exclusion from HA actions.
8. Evidence under `docs/evidence/cluster-1.0/` including fence transcripts and
   the double-write check.

## 15. Open questions

1. Resolved: no witness. Even clusters are allowed with majority quorum; a 2–2
   partition does not fail over, and 2-node clusters refuse HA (D-CL4).
2. Resolved: watchdog self-fence is **not** an acceptable provider or fence
   confirmation; it may exist only as a documented host-local mitigation.
3. Can the CP trigger failover while running on a node that itself fails? (No,
   by construction; is a passive HA sidecar worth it?)
4. Is BMC power-off sufficient for NFS, or is an export-level fence (disable
   export, revoke client) required?
5. Restart policy granularity: per VM, per group, or both?
6. Should guest health (monitor agent, ADR-026) become a failover signal?
7. How are BMC credentials rotated without a CP restart?
8. Resolved: `--attest`/self-attestation is not acceptable. Physical
   verification with recorded evidence, or a confirmed BMC power-off, is the
   only fence. `--no-guarantee` is explicitly outside the HA claim.
