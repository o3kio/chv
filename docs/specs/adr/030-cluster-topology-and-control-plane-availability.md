# ADR-030 — Cluster Topology and Control-Plane Availability

## Status

Proposed — 2026-12-08. Drafted for the `cluster-1.0` program
([brief](../../plans/2026-12-08-chv-cluster-program-brief.md) D2) and its
timeline ([transition plan](../../plans/2026-11-02-multihost-and-volvisor-transition.md)).

Relationship to existing decisions:

- **Executes** [ADR-029](029-multi-host-dispatch.md) for the control-plane →
  agent transport. This ADR does not re-decide transport, identity, endpoint
  authority, listener posture, or console routing; ADR-029 invariants I1–I12
  remain in force exactly as written.
- **Upholds** [ADR-011](011-single-node-controlplane.md) (one active control
  plane, SQLite in WAL mode, no leader election, no replication) and
  **does not amend** it. Control-plane HA is declared out of scope below.
- **Extends** [ADR-006](006-partition-policy.md): the partition policy is
  adopted unchanged and made concrete for the three partitions that a
  multi-host cluster can actually experience.
- **Extends** [ADR-003](003-node-state-machine.md): adds a membership/liveness
  dimension beside the existing scheduling states. ADR-003's states and
  transitions remain authoritative for scheduling; nothing here renames or
  removes them.
- **Amends** [`../../DEPLOYMENT-ARCHITECTURE.md`](../../DEPLOYMENT-ARCHITECTURE.md)
  §7 ("Host count: single host") only in the sense that the envelope gains a
  3–5 host row **after** the gates in this ADR and the P1/P2 gates pass. Until
  then the supported envelope is unchanged.
- **Does not** amend ADR-028, ADR-021, ADR-004, or ADR-012.

Canonical state tables, timers, and identity rules live in
[`2026-12-08-cluster-canonical-decisions.md`](../../plans/2026-12-08-cluster-canonical-decisions.md)
(D-CL3…D-CL5). If this ADR and that annex disagree, the annex wins until both
are corrected together.

## Context

### 1. What exists

The control plane is a single process with one SQLite database
(`crates/chv-controlplane-store/src/lib.rs`, WAL mode per
[ADR-011](011-single-node-controlplane.md)). Nodes exist only as rows created
by enrollment (`crates/chv-controlplane-service/src/enrollment.rs`); there is
no cluster entity, no membership table, no quorum, and no removal state. The
WebUI cluster page synthesizes a single cluster row in the BFF
(`crates/chv-webui-bff/src/handlers/clusters.rs:32-47`, hard-coded
`"cluster_id": "c-fleet-1"`, `"name": "default-fleet"`), which is a viewmodel,
not a stored fact.

Node scheduling state is ADR-003's `desired_state`/observed state
(`node_desired_state`, `node_observed_state`), with
`Draining`/`Maintenance` intents persisted by
`crates/chv-controlplane-store/src/nodes.rs` (`set_drain_intent` at
`nodes.rs:290-310`). `DrainNode` records intent only — it does not evacuate
(`crates/chv-controlplane-service/src/lifecycle.rs:1611-1652`).
`ResumeNodeScheduling` is the existing uncordon/cordon switch
(`crates/chv-controlplane-service/src/lifecycle.rs:1570-1609`).

Reachability is a heartbeat timestamp, `node_observed_state.last_seen_at`,
consumed by migration preflight with a 30 s freshness bound
(`crates/chv-controlplane-service/src/migration.rs:504,530-579`). There is no
"unreachable" state transition, no removal fence, and no notion of a node that
has left the cluster.

### 2. What the program needs

The `cluster-1.0` program requires that 3–5 hosts be managed as one fleet with
live migration and rolling upgrade. Those operations need facts the current
model does not carry:

1. **Membership** — which nodes are part of this cluster, and what it means for
   a node to be suspended, cordoned, removed, or gone.
2. **Management-plane availability** — what the product does when the control
   plane or a subset of nodes is unreachable, stated once instead of inferred
   per feature.
3. **A cluster identity** — an identity that survives a database restore, so a
   restored control plane can prove it is the same cluster and a stray second
   control plane can be rejected by agents.
4. **Quorum semantics for membership decisions** — an explicit, small rule that
   does not become a consensus protocol.

### 3. What the program explicitly does not need

Control-plane HA. ADR-011 already rejected leader election and replicated
SQLite as disproportionate at this scale, and the brief (§4 D2, §5) keeps that
decision. Adding a second active control plane would require a database
consensus design, a CP leader election, agent endpoint failover, and shared
certificate authority — none of which exists, and all of which would gate live
migration behind a distributed-systems project. Control-plane availability is
therefore delivered as **cold standby with documented restore**, not failover.

### 4. Constraints

- Agents must keep running VMs during a control-plane outage (ADR-006,
  ADR-011).
- A node must not be able to enroll itself into a cluster it was not invited
  to (ADR-029 §3 bootstrap token, `EnrollNode`).
- No new component may own cluster state; the control plane's SQLite remains
  the single writer.
- Every statement here is design-only until the gates pass; no cluster
  capability is claimed by this document.

## Decision

### 1. Topology

The supported cluster topology is **one active control plane plus N worker
nodes**, `N ∈ [3, 5]` for the qualified profile, with a soft upper bound of 20
nodes inherited from ADR-011. The control plane may run on a worker node or on
a dedicated host; this ADR does not require a dedicated management host.

`deployment.topology = multi-host` (ADR-029 §7) is the only switch that
permits a cluster to be declared. Under `single-host`, none of this ADR's
membership machinery is active, and the legacy implicit single-node default
(ADR-029 D-MH7 "single-node keeps the implicit default") is unchanged.

### 2. Cluster identity

The control plane MUST persist a singleton `cluster_identity` record:

| Field | Meaning |
|---|---|
| `cluster_id` | Opaque stable id generated at install (proposed: ULID). Not derived from hostname, CA, or node id. |
| `cluster_epoch` | Monotonic integer, incremented by the restore procedure and by any operator-forced re-adoption. |
| `created_at` | Install time. |
| `cp_instance_id` | Stable UUID generated once at first initialization and persisted. It survives restarts and is the identity agents pin. |
| `cp_boot_id` | Generated per process start. Diagnostic only; never authority. |

`cluster_id` is what the WebUI cluster page reports; the synthetic
`c-fleet-1` value is replaced by the stored id and MUST NOT be used as an
authority anywhere. `cluster_epoch` is the only mechanism by which a restored
control plane proves it supersedes an older one.

Agents MUST persist a `trusted_cp_instances` set written at enrollment and
changed only by an operator-signed trust artifact. An agent accepts only a
control plane whose `cp_instance_id` is in that set. It MUST also refuse
dispatch from a control plane presenting the same `cluster_id` with a **lower**
`cluster_epoch`, and MUST **fail closed on equal `cluster_epoch` with a
different `cp_instance_id`** rather than choose one. Equal-epoch/different-
instance is ambiguous authority, not a tie to break. A different `cluster_id`
requires an explicit per-node adoption step. This converts a restored
standby that was started by mistake into visible partial unavailability instead
of two control planes steering the same VM (D-CL5).

### 3. Membership model

Membership is a new dimension on the node, stored as
`nodes.membership_state`, orthogonal to ADR-003 scheduling state:

| `membership_state` | Meaning | Scheduling effect |
|---|---|---|
| `enrolled` | Identity issued, node has never reported inventory. | Unschedulable. |
| `active` | Inventory fresh within the liveness bound (§4). | ADR-003 state decides. |
| `suspect` | Missed liveness bound, below the eviction bound; may still hold leases. | Unschedulable for new work; running VMs untouched. |
| `unreachable` | Missed the eviction bound; no new dispatch. | Unschedulable; running VMs assumed still running locally. |
| `cordoned` | Operator suspended placement (`scheduling_paused = true`). | Unschedulable, still a full member, still votes. |
| `maintenance` | ADR-003 `Maintenance` intent, expressed here for completeness. | Unschedulable. |
| `removed` | Tombstone; identity revoked, endpoint tombstoned, leases fenced. | Not a member. |

Rules:

1. `membership_state` MUST NOT be inferred from ADR-003 readiness; a
   `TenantReady` node with a stale heartbeat is `suspect`/`unreachable`, not
   `Degraded`. This keeps "the node is broken" and "we cannot reach the node"
   distinct, which is required before HA fencing (ADR-034) can be safe.
2. Liveness bounds are the canonical values in **D-CL3**: heartbeat interval
   5 s, `t_suspect = 15 s`, `t_unreachable = 30 s`. The existing 30 s migration
   heartbeat bound (`migration.rs:504`) is a *preflight* gate; a document that
   restates different multiples (for example `3 ×` / `10 ×`) is superseded.
3. Reaching `unreachable` MUST NOT stop, restart, or fence any VM. It only
   removes the node from placement and dispatch. VM restart on another node is
   ADR-034's decision and requires a confirmed fence.
4. A node MUST NOT transition itself out of `removed`. Re-enrollment of a
   removed host creates a **new** `node_id` (new key pair, new serial, new
   endpoint generation). Reusing a `node_id` after `removed` is refused
   because stale leases, cached desired state, and peer expectations are keyed
   by it; the operator-facing cost (re-place the host) is accepted. See
   "Unresolved questions".

### 4. Quorum for membership decisions

Quorum is deliberately small and local to the control plane. It is **not** a
consensus protocol and does not replicate state.

- Every non-removed node carries `nodes.voting` (default `true`). The control
  plane does not vote; it is the counter.
- Quorum follows **D-CL4**: `membership_quorum = floor(V / 2) + 1`, where `V`
  is the fixed count of enrolled, non-removed voting members. The denominator
  does **not** shrink when nodes become unreachable.
- A voter counts toward the numerator only when its last heartbeat is at most
  `t_unreachable` old (D-CL3). Administrative state does not affect the
  numerator: a reachable `cordoned` or `maintenance` node still votes, and an
  unreachable node never votes regardless of its administrative state. A
  parked-but-stale node MUST NOT be counted as reachable.
- Even-sized clusters are permitted (4 voters → 3). A 2–2 partition yields
  `NoQuorum`; there is no tie-break that promotes one side.
- The control plane MUST evaluate quorum at the moment of the decision, and
  MUST persist the observed `V`, the counted members, and the verdict with the
  operation record.

When quorum is **not** met, the control plane MUST deny:

- new VM creates and new volume creates;
- every migration dispatch (live or pause-first);
- destructive topology mutations: node removal, network delete, volume
  destroy, certificate revocation of a live node, forced lease steal.

When quorum is **not** met, the control plane MUST continue to allow:

- reads, metrics, logs, console sessions, audit;
- stop/reboot of existing VMs on reachable nodes (ADR-006 allows this);
- drain intent recording (the intent is not destructive).

Quorum loss MUST NOT be reported as a cluster-wide failure: the cluster is
`degraded`, not `down`, and running workloads are unaffected.

### 5. Partitions and split-brain

Three partitions are distinguishable and are handled differently.

**(a) Partial node partition (CP up, some nodes unreachable).** Running VMs
continue. The CP stops placing and dispatching to those nodes, marks them
`suspect` then `unreachable`, and preserves their rows. It MUST NOT auto-remove
them: absence of evidence is not evidence of destruction, and auto-removal is
how a cluster converts a network fault into a double-write (ADR-034).

**(b) Control-plane outage (all nodes reachable from each other, CP down).**
ADR-006 applies verbatim at every node: preserve runtime state, self-heal local
infrastructure, deny new creates, deny migrations, deny destructive topology
mutations. Agents queue reports and flush them in order after reconnect
(ADR-011 guardrails). No node may promote itself to control plane.

**(c) Management-plane split-brain (two control planes).** Impossible by
construction while one process holds one SQLite file, but reachable by operator
error: a cold-standby host booted while the primary is alive. Controls:

1. The standby is a **stopped** control plane. The restore procedure (§6)
   requires the primary to be stopped and network-fenced before the standby
   starts; this is a documented operator step, not an automated one.
2. `cluster_epoch` monotonicity: a standby restored from a backup carries the
   epoch of that backup. Promotion runs `chv-controlplane adopt --new-instance`,
   which mints a **new** `cp_instance_id` and increments `cluster_epoch`; the
   new instance id is distributed to every agent as an operator-signed trust
   update **before** the CP serves. Two restores of the same backup therefore
   produce two different instance ids and cannot both be trusted (D-CL5).
3. Agent-side refusal: an agent accepts only instance ids in its
   `trusted_cp_instances` set, refuses a lower epoch for the same `cluster_id`,
   and fails closed on equal epoch with a different instance id. This converts
   the operator error into a bounded, visible failure on the nodes instead of
   two control planes steering the same VM.
4. Certificate authority: the standby must hold the same CA or the nodes will
   not trust it. CA key backup is therefore part of the standby procedure
   (§6), not an afterthought.
5. There is no automatic detection between two control planes because there is
   no CP↔CP channel and this ADR does not add one. Residual risk is stated in
   Consequences.

### 6. Cold standby and restore

The documented availability mechanism is restore, not failover:

1. **Backup unit** = SQLite database (existing pre-migration backups under
   `/var/lib/chv/backups/{db}.{timestamp}.bak`, ADR-011), the control-plane and
   node CA material (`/etc/chv/certs/ca.crt` + `ca.key`, the CP client CA, the
   CP server cert/key), the control-plane client identity, and
   `cluster_identity`. Losing the CA key means every node must re-enroll; that
   cost MUST be stated in the runbook.
2. **Restore** = stop CP, replace the DB file and certificate material on the
   standby host, run `chv-controlplane adopt --new-instance` (new
   `cp_instance_id`, `cluster_epoch + 1`), distribute the signed trust update to
   every agent, then start. Verify `cluster_id`, verify agents converge (§5.3),
   then re-issue any certificate that expired between backup and restore.
3. Restore loses every mutation after the last backup. There is no
   write-ahead shipping and none is proposed. The operator-facing RPO of the
   management plane is therefore the backup interval, and it MUST be published
   as such.
4. The control plane MUST NOT start on a host whose `cluster_identity` conflicts
   with a live epoch it can observe through a reachable agent. Failing to
   start is the correct outcome; two active control planes is not.

### 7. Node lifecycle

**Enrollment** (executes ADR-029 P1.6/P2.2): bootstrap token → node identity
issued (`CN=<node_id>`), serial recorded, `membership_state = enrolled`.
Enrollment is refused when quorum is not met, and refused when
`cluster.enabled = false`.

**Admission to service**: first inventory report with a validated
`advertise_addr`, matching certificate identity, and a compatible version
matrix entry (ADR-035) moves the node to `active`. A node that reports under a
topology it does not implement (ADR-029 §7) is refused.

**Cordon/uncordon**: `scheduling_paused` (ADR-029 P2.5/P2.8,
`lifecycle.rs:1570-1609`). Cordoned nodes keep voting and keep serving running
VMs.

**Drain**: intent only in v1 (existing behaviour). Evacuation is ADR-035's
job; this ADR only requires that drain does not change membership and does not
release leases until the last VM has genuinely moved.

**Removal** (executes ADR-029 P2.7): requires quorum, no running VMs unless
`allow_workload_stop = true` was explicitly set, no in-flight operations, and
every volume lease released or fenced.

`allow_workload_stop` is an **execution workflow**, not a bypass: the CP MUST
stop each VM on the node (graceful, then forced after the configured timeout),
confirm `Stopped`, release every `volume_lease`, and only then tombstone. If the
node is unreachable, removal additionally requires a **confirmed fence**
(D-CL3, hard power-off through BMC/PDU) and a CP-committed epoch advance so no
stale holder can write. If neither confirmed stop nor confirmed fence is
available, removal MUST be refused with `NODE_REMOVAL_UNSAFE`.

Certificate revocation is a management-plane control. It does **not** stop
vCPUs, does not stop guest disk writes, and does not release an NFS lease; it
MUST NOT be relied on as a data-plane fence. Removal revokes the certificate
serial (denylist, ADR-029 §3), tombstones the endpoint, reconciles in-flight
operations, and sets `membership_state = removed`. Removal is idempotent and
audited.

### 8. Control-plane HA is out of scope

Control-plane HA requires a separate ADR and MUST NOT be smuggled into this
program. Such an ADR must decide, at minimum: the database consensus or
external-DB model, CP leader election and fencing, agent endpoint failover and
how it interacts with ADR-029's learned endpoints and certificate pinning, CA
and secret distribution to multiple CP instances, and how a split CP pair is
fenced without fencing the VMs. Until that ADR exists and is qualified, the
product claims cold standby only.

## Consequences

### Positive

- One availability story, consistent with ADR-011 and ADR-006, instead of a
  per-feature improvization.
- Membership and liveness become explicit data, which live migration
  (ADR-033), rolling upgrade (ADR-035), and HA (ADR-034) all need.
- `cluster_epoch` + agent-side refusal turns a realistic operator error (boot
  the standby while the primary runs) into a visible, bounded failure.
- No new component, no consensus, no second writer.

### Negative

- Losing a majority of voting members blocks creates and migrations even
  though the surviving nodes are healthy. At 3 hosts, losing 2 stops new work.
  This is deliberate, and it is a real availability cost.
- Management-plane RPO equals the backup interval; the restore is manual.
- Re-enrolling a removed host requires a new `node_id`, which is operator
  work and invalidates any external automation keyed by the old id.
- Every node must now persist and check an epoch, which is new agent state
  that must survive agent restarts (it belongs beside the NodeCache, not in
  memory).

### Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Quorum rule blocks operations during a routine 2-node maintenance window | High | Medium | Cordon + drain serially, never two at once; publish the rule; `voting=false` available for genuinely non-voting hosts (documented, audited) |
| Operator boots a standby while primary runs | Medium | Critical (two writers to desired state) | Documented stop+fence step, epoch monotonicity, agent-side epoch refusal, restore runbook with a mandatory pre-check |
| CA key lost, restore requires full re-enrollment | Medium | High | CA key in the backup unit; documented re-enrollment path; test it once per release |
| Membership state drifts from ADR-003 scheduling state | Medium | Medium | Membership is derived only from heartbeat + explicit operator intents; scheduling reads ADR-003 only; a single writer computes both |
| `unreachable` mistaken for `dead`, VMs restarted without a fence | Low before ADR-034, then High | Critical (double-write) | ADR-034 owns restarts; this ADR forbids any restart on `unreachable`; negative test |
| Synthetic `c-fleet-1` leaks into new code as an authority | Medium | Low | Replace with stored `cluster_id` in the same change; grep-level check for the literal outside the BFF viewmodel |

## Alternatives considered

| Alternative | Why rejected |
|---|---|
| Replicated SQLite (LiteFS/rqlite) behind the existing store | New failure modes and a new operational dependency; ADR-011's single-writer model is load-bearing for idempotency and generation checks; not needed for 3–5 hosts |
| Raft/etcd for membership and CP election | A consensus protocol for a 3–5 node SMB cluster; the program's easiest defensible path is exclusion, not consensus (brief §3) |
| Active/active control planes with a shared database file on NFS | Two SQLite writers over NFS is a corruption path; also depends on ADR-031's substrate for the wrong reason |
| Control plane in Kubernetes with a leader-elected singleton | Adds a platform dependency the target customer does not run; moves the SPOF rather than removing it |
| Automatic CP failover via a VIP and a warm standby | Requires replication, fencing of the old CP, and CA distribution; that is the separate CP-HA ADR, not this one |
| Automatic node removal after heartbeat loss | Converts a partition into destruction and enables double-writes; explicitly rejected by ADR-006 and ADR-034 |
| Reusing `node_id` after removal | Stale leases, cached desired state, and peer expectations are keyed by `node_id`; resurrection is indistinguishable from a replay |
| Carrying membership in static configuration on the CP | Drift, no audit, no generation; ADR-029 D-MH4 rejects the same shape for endpoints |

## Implementation plan

Mapped to the program waves (brief §6).

**Wave 0 — Foundations**

- Proposed migration (next free number at implementation time):
  `nodes.membership_state`, `nodes.voting`, `node_liveness` observation
  columns, `cluster_identity` singleton, `cluster_epoch` in the CP config/state.
- Config: `cluster.enabled` (default `false`), inventory report interval,
  `t_suspect`/`t_unreachable` multipliers. Fail closed: `cluster.enabled` with
  `deployment.topology = single-host` is a startup error.
- Replace the BFF's hard-coded `c-fleet-1` with the stored `cluster_id`.
- Liveness state machine + unit tests in the store, no dispatch changes.

**Wave 1 (ADR-029 P1) / Wave 2 (P2)**

- Membership transitions wired to enrollment, inventory, cordon, drain intent,
  and removal (P2.7 tombstone + reaping).
- Epoch carriage in inventory and dispatch; agent-side persistence and refusal
  (new agent state beside the NodeCache).
- Node removal fence: certificate serial denylist, endpoint tombstone,
  in-flight operation reaping.

**Wave 3 — Operability**

- Cluster/node membership metrics and alerts: `chv_cluster_members_total{state}`,
  `chv_cluster_quorum_ok`, `chv_node_liveness_age_seconds`.
- `chvctl cluster status` and `chvctl node membership` surfaces.

**Wave 5 — Consumed by migration and upgrade**

- Migration preflight and rolling upgrade read membership, never heartbeats
  directly. `DrainNode` gains evacuation in ADR-035; membership semantics here
  do not change.

**Wave 7 — HA hand-off**

- ADR-034 consumes `suspect`/`unreachable` as its input signal and owns every
  VM restart decision. No HA code may modify membership.

**Wave 8 — Qualification**

- 3- and 5-host lanes; partition, CP kill, restore, and stray-CP drills.

## Qualification gates

Evidence artifacts under `docs/evidence/cluster-1.0/030-cp-availability/`.
A gate passes only with the artifact present and reviewed.

1. **Three-host fleet baseline**: `nodes` rows with populated
   `membership_state`, `advertise_addr`, `agent_grpc_address`,
   `agent_endpoint_generation`; `cluster_identity` present; UI shows the stored
   `cluster_id`.
2. **CP kill/restart with running VMs**: VMs keep running and keep their guest
   connectivity for the full outage; after CP restart every node returns to
   `active`, and no VM was restarted. Log + timestamped probe evidence.
3. **Partial partition**: block CP↔node traffic for one node; node becomes
   `suspect` then `unreachable` at the configured bounds; a create targeting it
   and a migration from it are refused with typed errors; an existing VM on it
   keeps running and is not restarted. Packet-capture or nft counter evidence.
4. **Quorum loss**: stop 2 of 3 voting members; creates/migrations/destructive
   mutations refused with a quorum reason; stop/reboot of an existing VM on the
   survivor succeeds; audit record contains `V`, counted members, verdict.
5. **Cold-standby restore drill**: from a backup taken with running VMs, restore
   DB + CA on a second host, run `adopt --new-instance`, distribute the trust
   update, and prove nodes re-converge with the same `cluster_id` and no VM
   re-creation. Include the measured RPO (time since backup) and restore
   duration.
6. **Stray-CP rejection**: start a standby restored from the same backup
   **without** promotion. It still carries the original `cp_instance_id` and
   epoch, so it is the *same* authority, not an ambiguous one; the supported
   path keeps it stopped and denies it service until `adopt --new-instance`
   mints a new id and increments the epoch (the stopped/fenced standby
   procedure). Then simulate the ambiguity D-CL5 actually names: two CPs
   presenting the same `cluster_epoch` with **different** `cp_instance_id`
   values MUST both be rejected by every agent (typed error, counted metric),
   VMs untouched, failure visible in the CP log.
7. **Node removal**: remove a node with no VMs; serial revoked; endpoint
   tombstoned; in-flight operations reconciled; re-enrollment with the same
   `node_id` refused; new `node_id` accepted.
8. **Removal with live workloads**: attempt removal (a) with a running VM and a
   live volume lease, and (b) with the node unreachable. Both MUST be refused
   with `NODE_REMOVAL_UNSAFE` unless the VM is confirmed stopped and the lease
   released, or a hard power-off is confirmed. Certificate revocation alone MUST
   fail this gate.
9. **Active-I/O lease expiry**: a holder that stops renewing MUST pause its VM
   within `t_self_pause`; a second host MUST NOT be granted the volume until
   pause/stop or hard power-off is confirmed. Guest writes must be proven
   stopped, not inferred from the lease record.
10. **Membership does not fence**: an `unreachable` node's VMs are still running
   when the node returns; no restart, no double-write; lease state consistent.
11. **Stale parked voter**: a `cordoned` node that becomes unreachable MUST NOT
   count toward quorum; a 4-node cluster with 2 reachable nodes MUST report
   `NoQuorum` and refuse failover rather than tie-break.
12. **Single-host regression**: `deployment.topology = single-host` with no
   `cluster.*` config behaves identically to the previous release
   (existing suite green, no new listener, no new state).

## Related documents

- [ADR-029 — Multi-Host Dispatch](029-multi-host-dispatch.md) (transport,
  identity, endpoints; executed, not re-decided)
- [ADR-011 — Single-Node Control Plane with SQLite](011-single-node-controlplane.md)
- [ADR-006 — Partition and Autonomy Policy](006-partition-policy.md)
- [ADR-003 — Node State Machine](003-node-state-machine.md)
- [ADR-002 — Control Plane to Node Boundary](002-control-plane-boundary.md)
- [ADR-034 — HA Fencing and Failure Recovery](034-ha-fencing-and-failure-recovery.md)
- [ADR-035 — Rolling Upgrade and Cluster Compatibility](035-rolling-upgrade-and-cluster-compatibility.md)
- [`../../plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §4 D2, §6
- [`../../plans/2026-11-02-multihost-and-volvisor-transition.md`](../../plans/2026-11-02-multihost-and-volvisor-transition.md) P1, P2, P2.7
- [`../../DEPLOYMENT-ARCHITECTURE.md`](../../DEPLOYMENT-ARCHITECTURE.md) §3.1, §5 UC-6, §7, §8 D1
- `crates/chv-controlplane-service/src/enrollment.rs`
- `crates/chv-controlplane-service/src/lifecycle.rs` (`DrainNode`,
  `EnterMaintenance`, `ResumeNodeScheduling`)
- `crates/chv-controlplane-store/src/nodes.rs`
- `crates/chv-webui-bff/src/handlers/clusters.rs`
- `docs/specs/cluster/cluster-control-plane-spec.md` (specification, owned by
  the same program)
