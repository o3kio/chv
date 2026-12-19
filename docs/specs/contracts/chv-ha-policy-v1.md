# CHV HA Policy v1
**Status:** Superseded by ADR-051 (2026-12-18) — Proposed 2026-12-08. Historical; do not implement the HA-lite host-fencing/VM-restart direction. The replacement is [`chv-control-plane-replication-v1`](chv-control-plane-replication-v1.md).
**Consumers:** `chv-controlplane-service` (HA coordinator, placement, lifecycle), `chv-agent-core` (lease enforcement, start refusal), `chvctl`, `chv-webui-bff`, operators, qualification harness
**Authority:** historical ADR-034 (HA, fencing, and failure recovery), superseded by ADR-051; constrained by ADR-011 (single active writer, amended by ADR-051) and ADR-031 (shared storage). ADR-034's ownership-lease/fencing invariants remain relevant only to live migration (ADR-033) and are not CHV's CP availability solution.

## 1. Purpose and scope

This contract defines HA-lite: which VMs are protected, how ownership is
leased, how a failed host is fenced, when a restart is permitted, and what
happens when the platform cannot prove safety.

In scope:

- HA group policy on a VM (`enabled`, `priority`, `anti_affinity`,
  `restart_order`, `max_restarts`, admission reserve);
- the fencing policy and its provider requirements;
- the VM ownership lease;
- refusal rules and their typed codes;
- split-brain semantics and the audited operator override;
- admission control after a node loss.

Out of scope:

- Historical scope note: control-plane availability is now ADR-051 active-passive SQLite replication with manual fenced promotion, not VM HA-lite. Automatic CP failover/leader election remains out of scope; VMs keep running during a CP outage (ADR-006).
- The historical "2-node cluster refuses HA because it has fewer than 3 voters" rule applies only to VM HA-lite, not to a two-host active-passive CP pair.
- application-level health checks and guest-level restart policy.
- multi-site DR and cross-cluster failover.
- watchdog/self-fence as a supported provider. It MAY be documented as an
  unsupported fallback; it MUST NOT be advertised as HA.

**No fencing means no HA.** A node without a working fencing provider is not
eligible to host HA-protected VMs, and a failover decision without a
successful fence MUST NOT proceed.

## 2. Normative terms

The key words **MUST**, **MUST NOT**, **SHOULD**, and **MAY** are normative.

| Term | Meaning |
|---|---|
| HA group | A named set of VMs with shared restart and anti-affinity policy. |
| Fencing | Proving the failed node cannot execute VM workloads before restarting them elsewhere. |
| Lease | The durable VM ownership record (`vm_ownership`), authorizing exactly one node to run a VM. It is the same record as `placement_epoch` in D-CL10, not a second mechanism. |
| Epoch | Monotonic per-VM `placement_epoch`; a higher epoch supersedes a lower one. |
| Quorum | A majority of the **configured** voting nodes, counted only when reachable by the CP (D-CL4). |
| Split brain | Two nodes believing they may run the same VM. |
| Admission reserve | Capacity held back on each node so a survivor can absorb failover. |
| Operator override | An explicit, audited action that changes HA state without meeting the automatic precondition. |

## 3. Wire/API shape

### 3.1 HA group policy

```json
{
  "ha_group_id": "ha-web",
  "enabled": true,
  "priority": 100,
  "anti_affinity": "ha-web-pair",
  "restart_order": 10,
  "max_restarts": 3,
  "restart_backoff_seconds": 30,
  "admission_reserve": {"cpu_percent": 20, "memory_percent": 20},
  "fencing": {
    "provider": "redfish",
    "credentials_ref": "secret://ha/fence/nas-bmc",
    "required": true
  }
}
```

Field rules:

| Field | Rule |
|---|---|
| `enabled` | Default `false`. Enabling without a fencing provider is `HA_WITHOUT_FENCING`. |
| `priority` | Higher wins when capacity is contested. Integer, default 0. |
| `anti_affinity` | Group label; two members MUST NOT run on one node. |
| `restart_order` | Lower restarts first within a group; ties break by `vm_id` ascending. |
| `max_restarts` | Restart attempts per failure window before the VM parks in `Failed`. `0` means "no automatic restart". |
| `restart_backoff_seconds` | Exponential backoff base between attempts. |
| `admission_reserve` | Per-node reserve held so failover fits; MUST be validated against the largest HA VM. |
| `fencing.provider` | `ipmi` or `redfish` in v1. |
| `fencing.credentials_ref` | A secret reference, never inline credentials. |
| `fencing.required` | MUST be `true` for `enabled=true`. A `false` value is `InvalidArgument`. |

### 3.2 Lease

```json
{
  "vm_id": "vm-123",
  "owner_node": "node-a",
  "epoch": 41,
  "expires_at": "2026-12-08T10:00:30Z",
  "fence_state": "held|fencing|fenced|failed|unknown"
}
```

Semantics:

1. Exactly one lease per VM, implemented as `vm_ownership` (D-CL10). A lease
   with a higher `epoch` supersedes any lower epoch, regardless of wall-clock
   time.
2. The owner renews the lease before `expires_at`; the values are D-CL3
   (`lease_ttl = 30 s`, renew every 10 s). A missed renewal makes the lease
   *eligible* for takeover, not automatically taken over.
3. A takeover MUST be preceded by a successful fence of `owner_node`. The
   fence result is recorded in `fence_state`.
4. `fenced` means the fencing provider confirmed the node is hard powered off
   (or the operator physically verified it and supplied evidence). `failed`
   means fencing was attempted and did not succeed. `unknown` means no attempt
   completed. A host MUST NOT attest its own fence; self-attestation is not a
   fence result.
5. A node MUST refuse to start or resume a VM whose lease names a different
   `owner_node` with an equal or higher epoch.
6. The restart transaction advances `placement_epoch` **and** every volume
   `epoch` for the VM in one CP commit; neither may advance alone (D-CL10).
7. `fence_state` is per-lease, not per-node, so the audit shows which decision
   fenced which workload.

### 3.3 Operations

| Operation | Shape | Notes |
|---|---|---|
| `POST /v1/ha/groups` | group policy | Validates fencing and capacity implications. |
| `POST /v1/vms/{id}/ha` | `{enabled, ha_group_id}` | Refused without a group-level fencing provider. |
| `POST /v1/ha/overrides` | `{scope, target, action, reason, evidence_note, expires_at}` | Audited; §3.4. |
| `GET /v1/ha/status` | leases, quorum, reserves | Read-only projection. |

### 3.4 Split-brain semantics and operator override

**Automatic path.** CP detects failure → evaluates quorum (no quorum:
`QUORUM_LOST`, stop) → fences the failed node (failure: `FENCE_FAILED`, stop)
→ only after `fence_state = fenced` allocates the next epoch and dispatches
restarts in policy order. A returned node sees a lease it does not own and
refuses to start its VMs.

**Ambiguity.** If the CP cannot tell whether the fence succeeded, the state is
`unknown`: the CP MUST NOT restart, alerts, and waits for an operator. This is
the one place where "unknown" is explicitly not success.

**No dual writer.** The NFS single-writer lease and the HA VM lease are
independent controls: fencing prevents a restart, the storage lease prevents an
attach. Both MUST hold before I/O resumes.

**Operator override.** A privileged, audited action with a mandatory reason and
evidence note:

| Action | Effect | Constraint |
|---|---|---|
| `mark-fenced` | Manual fence after verified power-off | Evidence note naming the method. |
| `release-lease` | Clears a stuck lease | Target confirmed down; storage lease released. |
| `abort-restart` | Stops a restart sequence | Leaves VMs parked in `Failed`. |

Overrides MUST NOT start a VM on two nodes, bypass quorum for an automatic
restart, or skip the storage lease. They expire and are recorded in
`audit_log` with actor, target, reason, and evidence.

## 4. Data model and invariants

1. A VM's HA membership and its lease are separate records. Disabling HA stops
   automatic restarts; it does not silently delete the lease.
2. Quorum follows D-CL4: a majority of the fixed configured voter count,
   counted only for voters whose heartbeat is at most `t_unreachable` old. An
   even cluster (4 voters → 3) is allowed; a 2–2 partition has no quorum and
   MUST NOT fail over. A 2-node cluster has fewer than 3 voters and refuses HA
   at enable time (`QUORUM_LOST`). There is no witness and no tie-break.
3. The CP is the only quorum evaluator. A node MUST NOT self-promote to
   running a peer's VM.
4. Admission: before restarting N VMs on survivors, the CP MUST verify that
   each survivor's committed vCPU/memory plus the restart set stays within
   `capacity − admission_reserve`. Otherwise `INSUFFICIENT_CAPACITY`.
5. Anti-affinity is evaluated across the restart set, not per VM. Two members
   of one group MUST NOT be placed on one survivor; otherwise
   `ANTI_AFFINITY_UNSATISFIABLE`.
6. Restart ordering is respected within a group; independent groups restart
   concurrently up to the admission bound.
7. Leases and fence results are durable before the first restart is
   dispatched. A CP crash after fencing but before restart is recoverable: the
   fence result is recorded, the restart is re-derived.
8. A fenced node that returns MUST NOT resume its VMs. Its agent checks the
   lease and refuses to start any VM whose lease it does not own.
9. Max-restarts exhaustion parks the VM in `Failed` with the attempt history
   preserved; it is not retried forever.

## 5. Error codes and mapping

| Contract code | Condition | `ChvError` | Retry |
|---|---|---|---|
| `HA_WITHOUT_FENCING` | HA enabled or requested without a working fencing provider | `InvalidArgument` / `Conflict` | No |
| `QUORUM_LOST` | Quorum absent for the failover decision | `Conflict` | No until quorum returns |
| `INSUFFICIENT_CAPACITY` | Survivors cannot hold the restart set within reserve | `ResourceExhausted` | No |
| `ANTI_AFFINITY_UNSATISFIABLE` | Restart set violates the anti-affinity group | `Conflict` | No |
| `HA_STORAGE_UNAVAILABLE` | A volume required by the restart set is unavailable or not on `nfs` | `BackendUnavailable` | Bounded, then Blocked |
| `FENCE_FAILED` | Provider reachable but did not confirm the fence | `BackendUnavailable` | Bounded, then manual |
| `FENCE_UNKNOWN` | Fence outcome ambiguous (no definite confirmation either way) | `Conflict` | No until inspected |
| `HA_FENCE_UNCONFIRMED` | A restart was requested without a confirmed fence | `FailedPrecondition` | No |
| `LEASE_CONFLICT` | A live lease with equal/higher epoch exists | `Conflict` | No |
| `HA_DISABLED` | HA operation on a VM with `enabled=false` | `Conflict` | No |

Rules: `HA_WITHOUT_FENCING` is the central safety refusal and MUST be raised
before any lease or restart is journaled. `FENCE_FAILED` MUST NOT be
downgraded to a warning; without a confirmed fence there is no restart.

## 6. Idempotency and retries

1. Fencing is retried with bounded backoff on transport errors, under one
   `operation_id`; a replayed fence returns the recorded result.
2. Restart dispatch is idempotent per `(vm_id, epoch)`: a duplicate dispatch
   for the same epoch is a no-op.
3. Lease renewal is idempotent and does not bump the epoch. Only a takeover
   bumps the epoch.
4. A CP restart re-derives the HA state machine from durable leases and fence
   records; it MUST NOT re-fence a node that is already `fenced` for the same
   epoch.
5. Refusals are terminal and journaled.

## 7. Compatibility and versioning

1. HA policy fields are additive; a VM without an HA group is unprotected and
   MUST NOT be reported as protected.
2. Lease and fence records are versioned by the store schema; a newer record
   the CP cannot interpret is refused, never downgraded to "unprotected but
   running".
3. Fencing providers are capability tokens; an unknown provider is
   `HA_WITHOUT_FENCING`, not a fallback.
4. Downgrading below an HA-capable release leaves leases in place but stops
   automatic restarts; the UI MUST show them as unprotected.
5. HA on even-sized clusters is allowed when there are at least 3 voters
   (4 → majority 3). A 2–2 partition has no quorum and does not fail over. A
   witness model is not required in v1.

## 8. Security

1. Fencing credentials are secret references resolved by the CP; they MUST NOT
   appear in logs, metrics, or API responses.
2. Fencing is a privilege-escalation surface (BMC power control). Access MUST
   be restricted to the HA coordinator identity and audited per invocation.
3. A compromised node MUST NOT be able to fence a peer. Fencing requests
   originate from the CP only.
4. Lease records are integrity-sensitive. They live in the CP store (authority)
   and are mirrored where needed for agent enforcement; an agent MUST NOT
   create a lease it was not granted.
5. The override API is admin-only and MUST require re-authentication for
   destructive actions if the auth model supports it.

## 9. Observability

| Metric | Type | Labels |
|---|---|---|
| `chv_ha_vms_total` | gauge | `state` (`protected`/`unprotected`/`failed`) |
| `chv_ha_fence_total` | counter | `provider`, `result` |
| `chv_ha_fence_duration_seconds` | histogram | `provider` |
| `chv_ha_restarts_total` | counter | `result` |
| `chv_ha_restart_latency_seconds` | histogram | `result` |
| `chv_cluster_quorum_state` | gauge | `state` (`healthy`/`lost`/`not_applicable`, D-CL12) |
| `chv_ha_lease_conflicts_total` | counter | `code` |
| `chv_ha_overrides_total` | counter | `action` |

Required logs: failure detection, quorum evaluation, fence request/result,
epoch allocation, restart dispatch, override. Required audit: every fence,
every lease takeover, every override.

Alerts: fence failed; fence unknown; quorum lost; restart latency above RTO;
lease conflict > 0.

## 10. Examples

HA enable refusal:

```json
{"code":"HA_WITHOUT_FENCING","vm_id":"vm-123",
 "message":"no fencing provider is configured for node-a; HA requires ipmi or redfish"}
```

Fence-then-restart:

```json
{"vm_id":"vm-123","failed_node":"node-a","fence_provider":"redfish",
 "fence_state":"fenced","old_epoch":41,"new_epoch":42,"restarted_on":"node-b",
 "restart_latency_seconds":38}
```

Anti-affinity refusal:

```json
{"code":"ANTI_AFFINITY_UNSATISFIABLE","group":"ha-web-pair",
 "message":"both members would restart on node-b; the only other node lacks nfs"}
```

Override:

```json
{"scope":"lease","target":"vm-123","action":"release-lease",
 "reason":"node-a power confirmed off at PDU; BMC unreachable",
 "evidence_note":"PDU outlet 14 shows 0A; photo attached to incident INC-77",
 "actor":"ops@example","expires_at":"2026-12-08T12:00:00Z"}
```

## 11. Open questions

1. Quorum for 2- and 4-node clusters: witness node, external quorum device, or
   refuse HA entirely? v1 refuses; the ADR should confirm.
2. Is fencing per node or per VM? Per node is operationally simpler; per-VM
   fence state is what the audit needs. This contract keeps the fence action
   per node and the state per lease.
3. Who runs the HA coordinator — the single CP process, or a separate
   component? ADR-011 forces the CP; a CP outage therefore means no failover.
4. Restart policy for VMs with local storage on a failed node: they cannot
   restart anywhere. Park in `Failed` with a clear reason, or refuse HA
   membership at enable time? Recommended: refuse at enable time.
5. Should `max_restarts` reset after a stable period, and what period?
