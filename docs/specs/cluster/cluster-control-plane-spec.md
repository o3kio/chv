# Cluster Control Plane Spec

**Status:** Proposed — 2026-12-08
**Owner:** `chv-controlplane-service` (orchestrator, enrollment, placement) and `chv-controlplane-store` (SQLite)
**Authority:** [ADR-011](../adr/011-single-node-controlplane.md) (single active writer, amended by [ADR-051](../adr/051-active-passive-control-plane-replication.md) for active-passive control-plane replication), [ADR-029](../adr/029-multi-host-dispatch.md) (remote dispatch), [ADR-003](../adr/003-node-state-machine.md) (partition policy), [ADR-030](../adr/030-cluster-topology-and-control-plane-availability.md) (Proposed; availability amended by ADR-051)

**Program:** [`docs/plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §D2.
**Contract:** proposed [`chv-cluster-api-v1`](../contracts/chv-cluster-api-v1.md). The contract owns wire numbering; this spec names fields only.

## 1. Purpose

Define how one active `chv-controlplane` (CP) manages a 3–5 host cluster:
join, advertise, inventory, heartbeat, health, placement, drain, removal,
partition behavior, and active-passive replication/fenced recovery. It fixes CP
behavior only. It creates no second serving CP, no second transport (ADR-029),
no second storage authority (ADR-028; the interim NFS class is in
[nfs-shared-storage-spec.md](nfs-shared-storage-spec.md)), and no second
scheduler.

## 2. Scope

- One active CP process/SQLite writer and one control-plane trust authority
  (single-host uses one CA; multi-host uses the separated node, CP server, and
  CP client CAs of ADR-029; ADR-011 as amended by ADR-051); one passive,
  non-serving replica on a second host when eligible.
- Membership lifecycle: enroll, advertise, inventory, heartbeat, health, cordon,
  drain, maintenance, uncordon, remove, revoke.
- Placement: required `node_id` when >1 schedulable node, least-allocated
  policy, anti-affinity data model.
- CP↔node partition and node↔CP partition behavior.
- Active-passive SQLite replication (verified snapshot bundle + continuous
  commit-ordered stream with durable peer ack) and manual fenced restore/
  promotion with an explicit RTO.
- CP-side API/proto surface; transport delegated to ADR-029.

## 3. Non-goals

- Automatic control-plane HA/failover: no leader election, consensus database,
  active-active/multi-writer SQLite, or automatic promotion. Membership quorum
  (ADR-030 §4) is not CP replication/promotion quorum. Active-passive
  replication and manual fenced promotion are specified in ADR-051 and
  [`control-plane-replication-spec.md`](control-plane-replication-spec.md).
- Tenant VM/volume backup/restore (ADR-036/E11); CP bundles/tables/routes are
  separate.
- Multi-site / stretched-cluster DR, or a general bin-packing scheduler.
- Tenant network/storage semantics (VLAN and NFS specs).
- Redefining ADR-029 cryptography, identity, endpoint semantics, or fallback.
- Automatic adoption of nodes or volumes that appear on the network.

## 4. Terminology

| Term | Meaning |
|---|---|
| Schedulable | `Ready`, not cordoned, not draining, not in maintenance, inventory fresh. |
| Fresh inventory | Reported within `inventory.stale_after` (45 s; §8.4). |
| Cordon | Stop new placements; running VMs continue; no evacuation. |
| Drain | Cordon + evacuate migratable VMs; non-migratable VMs block drain. |
| Maintenance | Drain complete; CP refuses all VM mutations on the node. |
| Endpoint generation | ADR-029 counter that invalidates pooled agent channels. |
| Placement decision | Persisted binding of a create/migrate intent to a node plus inputs. |
| Split CP | Two CP processes with distinct DBs claiming the same nodes. |
| Passive peer | Node agent storing encrypted replication artifacts and durably acknowledging positions; never a serving CP or SQLite writer. |
| Promotion | Manual, explicitly fenced restore of a verified point that increments `cluster_epoch` and mints a new `cp_instance_id`. |

## 5. Architecture

### 5.1 Shape

```text
 chvctl/UI ─► chv-controlplane (ONE active writer)
               BFF · orchestrator · placement · enrollment/CA · reaper
               replication coordinator · snapshots · optional S3 upload
               SQLite (WAL)
                 │ mTLS TCP (ADR-029)
        ┌────────┼─────────────────┐
     node A    node B (passive      node C … (3–5 hosts)
     agent+stord+nwd   artifact peer  agent+stord+nwd
                     agent+stord+nwd)

The passive peer is not a control plane: it stores encrypted artifacts over
the existing agent mTLS listener and never serves API/gRPC, opens SQLite
writable, runs CP workers, dispatches agents, or accepts mutations. The active
CP selects an eligible second host deterministically (lowest non-CP enrolled
node unless one is configured) and reports `local_only` when none exists.
```

The CP is the only writer of cluster intent. Agents execute cached desired state
during an outage (ADR-003/ADR-011). Nodes never coordinate placement among
themselves.

### 5.2 Membership, advertise, heartbeat

A node exists because an operator enrolled it with a one-time bootstrap token
(existing `EnrollmentService`, `proto/controlplane/control-plane-node.proto:522`),
never because it appeared on the network. Enrollment issues `node-client` and
`node-server` identities per ADR-029 §3; this spec adds no identity rules.

`advertise_addr`, `agent_grpc_port`, and transport are reported at enrollment
and every inventory cycle, persisted with `agent_endpoint_generation` (ADR-029
§4, transition plan §6.1). The CP MUST NOT derive an endpoint from `node_id`.
Single-host declarations with a TCP endpoint are refused (ADR-029 §7).

Heartbeat is the existing `ReportNodeInventory` cadence, not a new lease:
10 s reports carry capacity, versions, storage classes, network capabilities,
labels, authority mode. Health is **derived**, never reported: `Healthy`
requires a fresh report and a successful apply; `Unknown` is the default after a
CP restart until the first report. A separate lightweight heartbeat MAY be added
by the contract if 10 s inventory is too expensive; freshness rules are
unchanged.

**Membership quorum (ADR-030 §4, D-CL4):** the CP does not vote. Quorum is
`floor(V/2)+1` over the fixed count of enrolled, non-removed voting nodes,
counted only when their heartbeat is at most `t_unreachable` old. Administrative
state does not change the numerator or denominator. Without quorum the CP
denies creates, migrations, and destructive topology mutations but still allows
reads, console, stop/reboot, and drain intent.

### 5.3 Placement

Preconditions for create/migrate: node schedulable + fresh; serves the volume's
`storage_owner`/class ([volume contract](../contracts/chv-volume-backend-v1.md)
§3, §5); realizes every attached network (VLAN/uplink/MTU); has vCPU, memory
(+overhead), and per-class free storage; violates no hard anti-affinity.

`node_id` is **required** when more than one schedulable node exists; single-node
keeps the implicit default. Ambiguity is `PLACEMENT_NODE_REQUIRED`; the current
`ORDER BY enrolled_at DESC` pick (`crates/chv-webui-bff/src/handlers/vms.rs`) is
removed for multi-node.

**Least-allocated (Proposed, normative):** minimize
`cpu_alloc_ratio + memory_alloc_ratio` (`committed/capacity`), tie-break by
`node_id` ascending. No weights, no randomization. The decision and inputs are
persisted (§8.3) to reproduce the audit. Deliberately not an optimizer; it
satisfies ADR-029 D-MH7's "deterministic and auditable".

**Anti-affinity:** named CP-owned groups of VM ids with `enforcement ∈
{soft, hard}`. `hard` makes the placement predicate a refusal; `soft` records a
violation and warns. The former HA-lite pair rule is historical and
superseded by [ADR-051](../adr/051-active-passive-control-plane-replication.md);
operator-defined anti-affinity groups remain supported. Membership changes
never move a running VM implicitly.

### 5.4 Dispatch

All CP→agent calls use the ADR-029 resolver and `(node_id,
endpoint_generation)`-keyed pool. No crypto, no fallback, no second listener. A
failed TCP dispatch surfaces `BackendUnavailable`; it MUST NOT fall back to a
Unix socket (ADR-029 I5).

## 6. State machines

### 6.1 Node lifecycle

```text
 Enrolled ──first inventory──► Ready ◄──uncordon── Cordoned
    │ no inventory / bad cert   │ cordon             ▲
    ▼                           ▼                    │
 Revoked                     Cordoned ──drain──► Draining
                                                    │ drained
                                                    ▼
                                              Maintenance ──exit──► Ready
                                                    │ drain blocked
                                                    ▼
                                                 Degraded
```

- `Revoked` is terminal for the identity; re-enrollment mints a new serial and
  endpoint generation.
- `Unreachable`/`Partitioned` are **health overlays**, not lifecycle states. A
  `Ready` node with stale reports is `Ready + Unreachable`, never `Revoked`.
- `Draining` exits to `Maintenance` (drained) or `Cordoned` (operator cancel);
  a blocked drain never auto-cancels.
- Removal is `Draining → Maintenance → Removed` with a tombstone that preserves
  the id for audit and blocks reuse until an operator clears it. Removal with
  running VMs is refused unless the CP stops them, confirms `Stopped`, releases
  every volume lease, and only then tombstones; an unreachable node additionally
  requires a confirmed hard power-off (ADR-030 §7). Certificate revocation alone
  is not a data-plane fence.

### 6.2 Drain

Drain evacuates only **migratable** VMs ([live-migration spec](live-migration-cluster-spec.md)
§5.3). Local-disk, NAT/overlay, qcow2-shared, non-shared-memory, and passthrough
VMs block the drain with a typed per-VM report. The CP MUST NOT stop, delete, or
silently migrate a blocking VM. `DrainNodeRequest.allow_workload_stop`
(`control-plane-node.proto:439`) stays `false` for cluster drain; explicit
stop-and-evacuate is an operator action. No automatic host/VM HA action exists
(ADR-051 supersedes HA-lite).

### 6.3 Cluster state (derived, not stored authority)

```text
 Forming ─► Ready ─► Degraded ─► Partitioned ─► Recovering ─► Ready
```

`Forming` = <1 Ready member. `Ready` = all members Ready/fresh. `Degraded` = ≥1
Unreachable/Maintenance/Draining but writes safe. `Partitioned` = CP cannot
reach a majority, or any member stale beyond `t_unreachable` (30 s, D-CL3).
`Recovering` = after CP restart or heal until every member re-reports once.
Computed on read; never a reason to stop running VMs.

## 7. API and proto surface

Contract: proposed [`chv-cluster-api-v1`](../contracts/chv-cluster-api-v1.md).
Names/numbers/status codes are owned there; below is the required behavior set.

### 7.1 Existing RPCs reused

`EnrollNode`, `RotateNodeCertificate`, `ReportNodeInventory`,
`PauseNodeScheduling`, `ResumeNodeScheduling`, `DrainNode`, `EnterMaintenance`,
`ExitMaintenance` (`EnrollmentService`, `InventoryService`, `ReconcileService`;
`proto/controlplane/control-plane-node.proto:522-583`). Semantics change only as
§6 states.

### 7.2 Proposed additions/changes

| RPC / field | Purpose |
|---|---|
| `CordonNode` / `UncordonNode` | Separate "no new placements" from "evacuate"; drain currently conflates them. |
| `RemoveNode` | Terminal tombstone + in-flight operation reaping (P2.7 shape undecided). |
| `GetClusterState` | Derived state, member health, blocked reasons (BFF-facing, read-only). |
| `NodeInventory` additions | `advertise_addr`, `agent_grpc_port`, `agent_transport`, `cpu_baseline_fingerprint`, `export_ids[]`, `network_realizations[]`. Additive; no renumbering. The former HA-lite `fencing_*` fields are superseded (ADR-051) and not proposed. |
| `SetNodeLabels`, `SetNodeSchedulable` | Operator placement metadata; immutable during a non-terminal operation. |
| `MigrateVmRequest.mode` | `shared_storage_memory` \| `local_precopy` ([live-migration spec](live-migration-cluster-spec.md) §7); enum additive, HTTP field `mode`. |

`NodeInventory` already carries `vtep_ip`, `wireguard_public_key`,
`underlay_mtu`, `authority_mode` (`control-plane-node.proto:24-51`); additions
MUST NOT renumber them.

### 7.3 BFF / `chvctl`

Read: cluster state, node list (health/last-seen/version), drain progress with
blocked reasons, the placement decision for a VM. Mutate: cordon/uncordon,
drain with `--allow-blocked` (report only), maintenance, remove, revoke. UI
mutations use `mutateWithRefresh()`; the BFF never re-implements placement.

## 8. Data model

Additive migrations; numbering owned by the implementation PR. Timestamps are
UTC `text` as in `0001_initial.sql`.

### 8.1 `nodes` (existing + additive)

| Column | Meaning |
|---|---|
| `advertise_addr`, `agent_grpc_address`, `agent_grpc_server_name` | ADR-029 learned endpoint. |
| `agent_endpoint_generation`, `agent_transport` | Pool eviction key; `unix`\|`tcp`. |
| `schedulable`, `lifecycle_state`, `health_state` | Cordon bit; §6.1; `healthy`\|`suspect`\|`unreachable`\|`unknown`. |
| `fencing_provider`, `fencing_credential_ref` | Historical HA-lite fields only; superseded by ADR-051 and not part of cluster-1.0. |
| `cpu_baseline_fingerprint` | Homogeneous-CPU preflight. |
| `removed_at`, `tombstone_reason` | Removal audit. |

`nodes.certificate_serial` remains the revocation key (ADR-029 §3, rule 5).

### 8.2 Labels and anti-affinity

`node_labels(node_id, key, value)`; `anti_affinity_groups(group_id, name,
enforcement, created_at)`; `anti_affinity_members(group_id, vm_id)`. A VM is in
at most one hard group in v1; multiple memberships make the predicate ambiguous
and are refused.

### 8.3 `placement_decisions`

`decision_id, vm_id, operation_id, candidate_nodes_json, chosen_node_id,
policy ('explicit' | 'least-allocated' | 'implicit'), inputs_json, decided_at`.
`inputs_json` records capacity, per-candidate refusals, and soft violations.
Persisted before dispatch; losing the race is a `Conflict`, not a re-decision.

### 8.4 Freshness windows (single source)

The failure/heartbeat timeline is **D-CL3**
([canonical decisions](../../plans/2026-12-08-cluster-canonical-decisions.md)):
heartbeat 5 s, `t_suspect` 15 s, `t_unreachable` 30 s, `t_fence_eligible` 60 s,
lease TTL 30 s with renew every 10 s, self-pause 30 s. This spec MUST NOT
restate different values. Inventory staleness is a presentation bound on top of
the heartbeat: a node whose inventory is older than 45 s is not schedulable and
its health is `suspect`, but that is not a second failure clock.

| Constant | Default | Consequence |
|---|---|---|
| `heartbeat.interval` | 5 s (D-CL3) | Agent liveness. |
| `inventory.interval` | 10 s | Report cadence. |
| `inventory.stale_after` | 45 s | Not schedulable; health `suspect`. |
| `t_unreachable` | 30 s (D-CL3) | Health `unreachable`; drain/migrate source refuses. |
| `t_fence_eligible` | 60 s (D-CL3) | Historical HA-lite constant; no automatic fencing action exists (superseded by ADR-051). |
| `operation.reaper_interval` | 60 s | Existing reaper cadence. |

The migration precondition "source heartbeat fresh ≤ 30 s"
([`live-migration-spec.md`](../component/live-migration-spec.md) Phase 1) keeps
its stricter value unless the contract records a change.

## 9. Failure modes and recovery

### 9.1 CP down

Running VMs continue; agents execute cached state. Creates, migrations, deletes,
topology mutations, and membership changes are denied (the API is the CP).
Agents queue bounded telemetry and flush on reconnect (ADR-011).
Running workloads and guest networking continue (ADR-006). Recovery is a
manual, fenced promotion of the newest verified replica/snapshot point
(ADR-051 §5): verify integrity, restore DB + matching credential key + certs +
cluster identity, run `adopt --new-instance`, distribute the signed trust
update and record a durable ack from every enrolled, non-removed agent, then
wait `Recovering → Ready`. No automatic failover; VMs are not restarted.

### 9.2 Node down

Health `unreachable` after `t_unreachable` (30 s, D-CL3); cluster `Degraded`.
VMs on the node stay down until it returns or an operator acts; the CP MUST NOT
restart them elsewhere on its own (HA-lite is superseded by ADR-051).
Inventory for an unreachable node is **stale, not deleted**; placement MUST NOT
use stale capacity, and stale storage/network observations are `unknown`, never
healthy.

### 9.3 Two CP instances (split CP)

There is no election, so two serving CPs must be impossible to run
accidentally:

1. Startup takes an exclusive DB-directory lock plus a DB file-identity check;
   a second CP on the same DB fails startup.
2. A passive replica stores encrypted artifacts only and never serves or opens
   SQLite writable; it cannot become an active CP without promotion.
3. A second CP on a *copied* DB is the dangerous case. `cluster_identity`
   (UUID in the DB and `/etc/chv/cluster_id`) MUST match; a restored DB is
   promoted with `adopt --new-instance` after recorded old-CP stop/fence
   confirmation, minting new `cp_instance_id` and incrementing `cluster_epoch`
   (ADR-030 §2, D-CL5, ADR-051 §5). Agents accept only instance ids in their
   signed, durably applied trust set, refuse a lower epoch, and **fail closed
   on equal epoch with a different instance id**.
4. Detection: conflicting preferred generations cause the agent to refuse a
   regressing generation and report `SPLIT_CONTROL_PLANE`.

Resolution is operator-only: stop/fence the unauthorized CP, restore the
authoritative verified point, re-enroll nodes if the wrong CP minted their
certificates; no automatic repair or automatic failover is claimed.

### 9.4 Stale generation

Every mutation carries a desired generation; the store enforces compare-and-swap
(`Conflict`). A stale **endpoint** generation evicts the pooled channel (ADR-029
I7). Stale **inventory** invalidates placement inputs and forces a re-decision.
A stale **operation** past its stall timeout is failed by the reaper; no
automatic retry.

### 9.5 Clock skew

The CP NEVER orders events by agent wall-clock; `reported_unix_ms` is an
observation and freshness uses CP receipt time. Skew > 60 s is a node warning and blocks automatic lease/HA-lite actions that
would depend on it; cluster-1.0 has no host HA/fencing action (superseded by
ADR-051). Audit/evidence timestamps are CP-generated.

### 9.6 DB corruption/loss

Startup integrity check fails closed (ADR-011). Recovery is verified restore/
promotion from the newest contiguous replica/snapshot point (§12,
[`control-plane-replication-spec.md`](control-plane-replication-spec.md)) plus
node re-report; gaps/checksum failures fail closed to `restore_required` and no
partial repair is attempted in v1.

## 10. Security

Transport, identity, CA separation, revocation, and console tokens are ADR-029's
and MUST NOT be restated or weakened here. Per-node agent credentials (#1054,
ADR-029 §6.2) replace the shared bearer token for new and remote dispatch: they
are bound to one node id/audience, minted at enrollment and rotated atomically
with node certificates, and revoked per node. The CP stores the secret encrypted
at rest with the credential-encryption key (not a one-way hash, because it must
present the credential to the agent on dispatch); the agent persists it as
mode-0600 `node-credential.json` in its identity generation. Neither side logs
it or writes it to audit rows/cache.json; audit rows record only non-secret
credential binding evidence. The legacy shared bearer token remains a
single-host compatibility fallback only. Multi-host remains code-supported and
unqualified.
Placement/membership mutations require an operator role and are audit-logged;
removal and revocation are admin-only. Inventory is untrusted input: sizes,
labels, and capability claims are bounded and validated, and a node cannot
enlarge its schedulable capacity past a configured ceiling. The replication
snapshot bundle contains the CA key, DB, credential-encryption key, and cluster
identity; it MUST be client-side encrypted with a separate recovery key (§12.2,
ADR-051) and never stored plaintext or sent over untrusted transport.

## 11. Observability

| Metric (Proposed) | Type | Labels |
|---|---|---|
| `chv_cluster_nodes` | gauge | `state`, `health` |
| `chv_cluster_state` | gauge | `state` |
| `chv_node_inventory_age_seconds` | gauge | `node_id` |
| `chv_placement_decisions_total` / `_refusals_total` | counter | `result`/`reason`, `policy` |
| `chv_drain_blocked_vms` | gauge | `node_id` |
| `chv_cp_dispatch_failures_total` | counter | `node_id`, `method`, `class` |
| `chv_cluster_clock_skew_seconds` | gauge | `node_id` |
| `chv_cp_replication_state` | gauge (one-hot) | `state` |
| `chv_cp_replication_lag_seconds` | gauge | none |
| `chv_cp_replication_peer_ack_age_seconds` | gauge | none |
| `chv_cp_replication_failures_total` | counter | `reason` |
| `chv_cp_snapshot_last_verified_timestamp_seconds` | gauge | none |
| `chv_cp_snapshot_failures_total` | counter | `reason` |
| `chv_cp_s3_state` | gauge (one-hot) | `state` |
| `chv_cp_s3_last_success_timestamp_seconds` | gauge | none |

Logs: one structured event per membership transition, placement decision, drain
block, split-CP detection, replication generation/state transition, snapshot
verification/retention, S3 upload, and promotion/restore with `node_id`,
`operation_id`, `generation`, and no secrets.
Alerts: not `Ready` > 10 min; node `unreachable` > 5 min; inventory age > 2×
stale; `SPLIT_CONTROL_PLANE` (page); peer lag/ack age over threshold;
`restore_required`; missing/stale verified snapshot; required S3 failure.
Replication status is exposed via `GET /v1/control-plane/sync` with states
`in_sync`, `syncing`, `degraded`, `local_only`, `restore_required` (and
`disabled`) plus separate S3 state; see the replication contract.

## 12. Performance and SLO

### 12.1 Management-plane RTO/RPO

| Objective | Target | Measurement |
|---|---|---|
| RTO (manual fenced promotion) | **≤ 60 min** for 5 nodes (design target) | Timed drill: loss declared → stop/fence confirmed → restore/promote → restored CP serving reads + accepting inventory. |
| RPO (management state) | newest durable peer acknowledgement during normal operation; **≤ 15 min** fallback to newest verified local/peer/S3 snapshot | Age/lag of acked `(generation, position)` or newest verified snapshot at loss; never zero. |
| RPO (certs/CA) | restore-point age | Certs/CA, credential key, and cluster identity are inside every verified bundle; CA loss without a restorable bundle = full re-enrollment (disclosed). |

The RTO covers the management plane only; running VMs are unaffected and are not
part of the number. No scale claim beyond 5 nodes / 100 VMs: design targets are
inventory apply p99 < 50 ms, placement p99 < 50 ms, 10 concurrent reports
unqueueued — measured in [qualification](cluster-qualification-spec.md), not
claimed.

### 12.2 Replication and verified snapshots

Normative detail is in [ADR-051](../adr/051-active-passive-control-plane-replication.md),
[`control-plane-replication-spec.md`](control-plane-replication-spec.md), and
[`chv-control-plane-replication-v1`](../contracts/chv-control-plane-replication-v1.md).

1. Periodic SQLite online snapshot every 15 min, retaining 96 verified copies
   under `/var/lib/chv/backups/control-plane/`, in addition to the existing
   pre-migration backups (last 10, ADR-011). Snapshots use SQLite online backup/
   `VACUUM INTO`, pass `PRAGMA integrity_check`, and are deleted/quarantined on
   verification failure, never overwriting the newest good copy.
2. Bundle the DB, `/etc/chv/encryption.key`, configured CA/CP certificate/key
   material (`/etc/chv/certs/` and `/etc/chv/pki/` layouts), and cluster
   identity; encrypt client-side with a per-bundle DEK wrapped by a separate
   recovery key that never enters the bundle or S3.
3. If an eligible second host exists, replicate encrypted artifacts to its
   agent receiver by default over the existing mTLS listener with durable
   acknowledgements; also maintain a checkpoint-safe commit-ordered stream with
   generations/positions. S3 upload of verified encrypted snapshot bundles is
   optional in v1 (`required = false` default) and can become mandatory later
   without format change; RustFS is the reference S3-compatible test target.
4. Restore/promotion drill: stop and fence old CP with recorded confirmation,
   verify newest contiguous point, place cluster identity, restore DB/key/certs,
   run `adopt --new-instance`, distribute trust update, start, confirm
   `Recovering → Ready`, no VM recreation, and no re-enrollment storm.

## 13. Rollback

`cluster.enabled` and per-capability flags default off (brief §6); disabling
returns single-node behavior without deleting cluster rows. Schema migrations
are forward-only (ADR-011); rollback is restore-from-backup, not down-migration.
An N-1 binary is supported only inside the compatibility matrix; outside it,
restore the N-1 DB as well. Node removal is reversible only by re-enrollment
with a new identity.

## 14. Qualification

1. 3/5-node fleets from packages; every node has `agent_grpc_address`; no CP on
   node-only hosts (ADR-029 P2 gate).
2. Ambiguous create refused without `node_id`; least-allocated is deterministic
   across runs; every decision row reproduces.
3. Drain: only-migratable host → `Maintenance`; one local-disk VM blocks and is
   not stopped.
4. Partition 2 min: VMs run, creates denied, heal converges, no duplicate ops.
5. Split CP: copied DB with different cluster id refused; same id + same DB
   path fails the lock.
6. Clock skew 5 min: placement uses CP time; skew warning is emitted with a
   typed reason; no automatic HA/fencing action exists in cluster-1.0.
7. Active-passive promotion/restore within §12.1 RTO, with timed transcript
   and post-restore create/delete; peer ack/restart reset, offline-peer
   generation boundary, gap/checksum `restore_required`, fenced/stale-CP refusal,
   optional/required S3 (RustFS), and all WebUI sync states (ADR-051 gates).
8. Control-plane outage with running VMs: guest connectivity continues, VMs are
   not restarted, management mutations/migrations are denied, and agents
   reconverge after recovery.

## 15. Open questions

1. Resolved by ADR-051: active-passive SQLite replication/manual fenced
   promotion is in scope; automatic CP failover/leader election is not.
2. Which checkpoint-safe WAL/change capture mechanism and default peer quota/
   retention profile will E14 select after crash/backpressure qualification?
3. Split heartbeat from inventory, and at what cadence for 20+ nodes?
4. Does `RemoveNode` retain inventory history indefinitely?
5. Is the cluster-id check sufficient, or is an out-of-band arbiter required?
6. Is soft anti-affinity needed in v1, or only `hard`?
7. Who owns per-node capacity ceilings — CP config, node config, or both?
8. Should a legacy host-HA refusal/deprecation notice surface remain for older
   configs? HA-lite is superseded by ADR-051, so this is informational only.
