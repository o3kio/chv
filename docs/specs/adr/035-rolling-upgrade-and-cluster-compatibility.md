# ADR-035 — Rolling Upgrade and Cluster Compatibility

## Status

Proposed — 2026-12-08. Drafted for the `cluster-1.0` program
([brief](../../plans/2026-12-08-chv-cluster-program-brief.md) D7) and its
timeline ([transition plan](../../plans/2026-11-02-multihost-and-volvisor-transition.md)).

Relationship to existing decisions:

- **Amends** [ADR-007](007-upgrade-rollback.md)'s rollback promise **for the
  cluster profile only**. ADR-007 promises one-step rollback to the previous
  tested node bundle; in a cluster there is no supported in-place downgrade,
  and rollback is restore-from-backup plus reinstall (§6). Single-host
  behaviour is unchanged.
- **Extends** [ADR-007](007-upgrade-rollback.md)'s compatibility matrix: the
  matrix becomes machine-enforced per node, with a version handshake and
  feature flags, and N-1 is mandatory.
- **Depends on** [ADR-033](033-live-migration-shared-storage.md) for
  evacuation, [ADR-030](030-cluster-topology-and-control-plane-availability.md)
  for membership/quorum,
  [ADR-051](051-active-passive-control-plane-replication.md) for the
  pre-upgrade control-plane backup, and
  [ADR-036](036-backup-and-restore-architecture.md) for tenant VM/volume
  backup.
- **Does not amend** ADR-011 (single active control plane), ADR-029
  (transport), ADR-031 (storage), or ADR-021 (fabric).
- **Replaces the absent mechanism**: `DEPLOYMENT-ARCHITECTURE.md` §6 states
  that rolling node upgrade is not available, and `SystemdNodeUpgrader` was
  deleted in #213. This ADR defines what replaces it.

Capability tier: **design-only** until the Qualification gates pass. No rolling
upgrade engine exists today.

## Context

### 1. Upgrades are currently all-or-nothing per host

`DEPLOYMENT-ARCHITECTURE.md` §6 records that a rolling node upgrade is absent;
the old `SystemdNodeUpgrader` was deleted in #213. `DrainNode` persists intent
(`crates/chv-controlplane-service/src/lifecycle.rs:1611-1652`) but does not
evacuate, and `EnterMaintenance` (`lifecycle.rs:1654-1684`) is an intent, not an
orchestration. In practice an operator stops the host's VMs, upgrades, and
starts them again, or accepts a cluster-wide outage.

The compatibility matrix exists as data and a checker:
`crates/chv-controlplane-service/src/compat.rs:1-80` defines `Component`
(`agent`, `stord`, `nwd`, `controlplane`, `chvctl`), loads a TOML matrix, and
compares semver ranges. It is not wired into enrollment, dispatch, or a rollout
procedure, and it has no notion of API or feature compatibility.

### 2. The control plane is a singleton, and that shapes the order

ADR-011 keeps one active control plane on SQLite; ADR-051 (design-only) permits
one passive, non-serving replica and manual fenced promotion, but there is no
automatic CP HA/failover (ADR-030 §8). A CP upgrade is a management-plane
outage: the CP stops, the binary and schema change, and it starts again.
Workloads keep running because agents are autonomous during CP absence (ADR-006,
ADR-011 guardrails), but no creates, migrations, or topology mutations can be
issued while it is down. A passive peer may receive replicated artifacts across
the upgrade and must fail closed to `restore_required` on any epoch/generation/
schema skew rather than serving or auto-promoting.

That makes the safe order **control plane first, then workers one at a time**:
the new CP must understand the old (N-1) agents that are still running, and the
new agents only ever talk to the new CP. The reverse order would require the old
CP to understand new agents, i.e. forward compatibility, which this ADR does
not claim.

### 3. Evacuation is the prerequisite

A host cannot be rebooted for a hypervisor or kernel upgrade while its VMs run.
Draining by stopping VMs is an outage; the program's reason for live migration
is to avoid it. Rolling upgrade therefore consumes ADR-033 and is gated on it:
if a VM cannot be migrated, the drain cannot complete, and the rollout must
stop rather than silently stop the VM.

### 4. Data migrations are the irreversible step

The control plane's SQLite schema is migrated by
`cmd/chv-controlplane/migrations/` (currently at `0072_*`). A migration that
drops or rewrites data cannot be undone by swapping the binary back, and an old
binary may not understand a newer schema. ADR-007's "one-step rollback" assumes
the schema is compatible in both directions, which is not true for every
migration.

The existing pre-migration `.bak` mechanism (ADR-011) is the only real undo.
The upgrade procedure must make that backup mandatory and must never present a
binary downgrade as rollback.

### 5. The profile is small and quorum-bound

At 3–5 hosts, taking one host out must still leave quorum (ADR-030 §4) and
enough capacity for every evacuated VM (ADR-033 §4). Two simultaneous drains
can lose quorum or capacity, so "one at a time" is a safety rule, not a
performance preference.

### 6. Version sources of truth

`VERSION` is the release version; `scripts/version.sh` derives package
versions; `rust-toolchain.toml` pins the build toolchain; Cloud Hypervisor is
pinned (v53.0 in the current tree). The compatibility matrix must be generated
from, or checked against, these sources rather than hand-maintained in a second
place.

## Decision

### 1. Version handshake

Every component reports, on enrollment, inventory, and every dispatch
handshake:

```
{ component, version (semver), api_version (integer), protocol_version (integer),
  feature_flags (set), build_id }
```

- The control plane persists the last accepted tuple per node.
- A node outside the matrix is refused at enrollment and at dispatch with a
  typed `VersionIncompatible` error naming component, running version, and the
  accepted range.
- An agent that receives a CP `protocol_version` it does not support refuses
  the command, reports `VersionIncompatible`, and keeps its VMs running
  (ADR-006).
- Feature flags are additive. The CP MUST NOT use a feature a node has not
  advertised; it MUST NOT infer capability from a version string alone.

### 2. Compatibility matrix

- **N-1 is mandatory from the first cluster-capable release onward.** CP `N`
  supports agents/stord/nwd `N` and `N-1` on the same major; it does not
  support `N+1`. Agents `N` support CP `N`. This is the only production skew
  claim.
- **Bootstrap exception (D-CL11).** The first upgrade *to* a cluster-capable
  release has no N-1 agent containing E07/E09, so it is **stop-based**: stop
  VMs, upgrade the fleet, start VMs. It MUST NOT claim live evacuation. The N-1
  rule applies from the first release that ships shared storage and shared
  migration; the matrix marks that baseline explicitly and distinguishes
  `bootstrap` from steady-state N-1.
- The matrix is a release artifact (TOML, loaded by `compat.rs`), generated per
  release and tested in CI with the actual N-1 binaries. A matrix entry that
  was not exercised by the N-1 lane is a release blocker.
- The matrix covers: control plane, agent, stord, nwd, Cloud Hypervisor, host
  helper bundle, control-plane DB schema version, and the cluster protocol
  version. `chvctl` is checked client-side but does not gate a node.
- Unknown component or version → refuse. There is no "assume compatible".

### 3. Upgrade order

The supported order is:

1. **Control plane** — stop, backup, install, migrate, start, verify.
2. **Workers, one at a time** — cordon, drain, maintain, upgrade, rejoin,
   soak, uncordon; then the next worker. For the **bootstrap** upgrade only,
   the drain step is replaced by a documented stop/start of the worker's VMs,
   and the release claim is narrowed accordingly.
3. **The control-plane host last**, if it is also a worker: its CP binary was
   already upgraded in step 1, so the host reboot only takes the (new) CP down
   for the reboot window; drain it like any other worker.

No other order is supported in v1. Upgrading workers before the CP is refused
by the control plane (it would require forward compatibility).

### 4. Worker upgrade state machine

For each worker, in order:

1. **Preflight**
   - cluster healthy; membership quorum holds with the node cordoned (cordoned
     members still count, ADR-030 §4; membership quorum is not CP
     replication/promotion quorum);
   - survivors have capacity for every VM after any configured reserve;
     superseded HA-lite `ha_reserve`/restart placement is not implemented
     (ADR-051/E14);
   - every VM is `shared`-migratable (ADR-033 §4), or the operator explicitly
     set `allow_workload_stop = true`;
   - a fresh pre-upgrade control-plane backup exists (ADR-051);
   - the new bundle's signature and version are verified, and the matrix admits
     the node's current version → target version;
   - the node has no in-flight operation, migration, snapshot, or restore;
     if the node is the passive CP replication peer, replication state is
     recorded and fail-closed skew to `restore_required` is expected until the
     upgraded CP re-establishes a compatible generation.
2. **Cordon** — `scheduling_paused = true` (existing
   `ResumeNodeScheduling` surface, `lifecycle.rs:1570-1609`). No new placements.
3. **Drain** — evacuate VMs one at a time with ADR-033 `shared` migration. Wait
   for each operation to reach `Completed` (or an explicit terminal failure)
   before starting the next. A failed migration aborts the drain: the node stays
   cordoned, already-migrated VMs stay where they are, and the rollout stops.
4. **Confirm empty** — zero VMs, zero volume leases, no pending operations.
5. **Maintenance** — `EnterMaintenance` intent (`lifecycle.rs:1654-1684`);
   agents stop accepting work.
6. **Upgrade** — stop `chv-agent`, `chv-stord`, `chv-nwd` in order; install the
   bundle; apply node-local config/migrations; reboot if the bundle requires a
   kernel or hypervisor change.
7. **Rejoin** — agent starts, reports inventory and the new version tuple, and
   proves: storage mount valid, network VLAN/bridge/MTU ready, Cloud Hypervisor
   version correct. HA-lite fence eligibility is historical and not required
   (ADR-051/E14); a repurposed passive replication peer must not be presented
   as an automatic HA target.
8. **Soak** — a configurable health window (default 30 min) with no failed
   health check, no crash loop, and stable metrics.
9. **Uncordon** — clear `scheduling_paused`; the node returns to placement.
10. **Next node** — only after the soak passes and the cluster is healthy.

The rollout is a journaled operation (`upgrade_runs` +
`upgrade_node_steps`), one node at a time, resumable after a CP restart. It is
not a shell script that loops over hosts.

### 5. Drain policy

- Default `allow_workload_stop = false`. A VM that cannot migrate blocks the
  drain and therefore the rollout. That is the correct default for a product
  whose migration path exists.
- `allow_workload_stop = true` stops non-migratable VMs (downtime), records
  each stop, and restarts them after the node rejoins. It is an explicit,
  audited operator choice, never a fallback the controller takes on its own.
- Drain is not complete until the node has zero VMs and zero leases. A VM that
  is "stopped but still attached" keeps the lease and blocks the upgrade.

### 6. Control-plane upgrade and rollback

**Procedure:** stop CP → mandatory pre-upgrade backup → install new bundle →
run forward-only migrations → start CP → verify (`cluster_id`, schema version,
all nodes' version tuples, a read/write smoke test).

**Rollback:** there is **no in-place downgrade**. Rollback is:

1. stop the CP;
2. restore the pre-upgrade database backup (and certificate material if it
   changed);
3. reinstall the **previous** bundle on the CP host (and on any node already
   upgraded, if a full-fleet rollback is required);
4. start and verify.

This is a rebuild, not a downgrade. It loses every mutation after the backup
(RPO = backup interval) and takes longer than the upgrade. It MUST be documented
with those costs, including that a partially upgraded fleet is rebuilt node by
node.

**Forward-compatible, forward-only migrations:**

- Every migration is additive or expand/contract: add columns/tables in release
  N, stop using them in N+1, remove them in N+2. No destructive change in the
  same release that changes behaviour.
- Every migration has a monotonically increasing schema version. The CP refuses
  to start if the database schema version is **higher** than the binary's
  maximum (this is what makes an accidental old-binary start fail closed rather
  than corrupt data).
- A migration that must rewrite data requires a fresh backup and an explicit
  operator confirmation recorded in the upgrade journal.
- A failed migration leaves the CP not started; restore the backup. Never
  "fix forward" on a production database without a backup.

ADR-007's one-step node-bundle rollback remains the promise for a single host.
For a cluster, this section supersedes it.

### 7. Failed upgrade

- Any failure at any step stops the rollout immediately. The next node is not
  touched.
- The failed node remains cordoned/maintenance, running the old or new bundle
  but serving no VMs. It is visible as `upgrade_failed` with the failing step
  and error.
- Recovery options are: retry the same bundle, or remove the node from the
  cluster (ADR-030 §7) and rebuild it. Rebuilding from the pre-upgrade image is
  node recovery, not a supported in-place downgrade, and MUST NOT be described
  as rollback.
- A fleet left at N/N-1 is supported and keeps running, but the rollout is
  **not complete**: the cluster reports `upgrade_in_progress`/`degraded` until
  every node is on N or the failed node is removed. "Mostly upgraded" is not a
  supported end state.

### 8. Capacity, quorum, and concurrency

- One worker at a time. The controller MUST refuse a second concurrent drain
  while an upgrade run is active.
- Quorum is checked before cordon and before each node. At 3 hosts, a 2-node
  drain is refused; at 5, one at a time is still the rule.
- Capacity is checked against the survivors' allocatable resources minus
  `ha_reserve`. If the VMs do not fit, the drain is refused before any
  migration, not discovered halfway through.
- Migrations during drain are bounded by the existing per-node in-flight limit;
  the controller serializes them per host.

### 9. What is not claimed

- No zero-downtime upgrade. Worker upgrades cause migration blackouts
  (ADR-033), and CP upgrades cause a management-plane outage.
- No in-place downgrade, no N+1 compatibility, no cross-major upgrade.
- No upgrade of a node whose VMs cannot be evacuated without an explicit
  stop-workload decision.
- No automatic OS major-version upgrade; the bundle targets a supported base
  image.
- No upgrade while the cluster is quorum-loss, storage-degraded, or has a
  failed node already awaiting repair.

## Consequences

### Positive

- A repeatable, one-host-at-a-time upgrade with a real evacuation instead of a
  cluster outage.
- N-1 becomes an enforced, tested property rather than a hope.
- Rollback is honest: restore + reinstall, with a stated RPO, instead of an
  in-place downgrade that may corrupt data.
- Feature flags prevent a new CP from sending commands an old agent cannot
  execute.
- A failed node stops the rollout instead of spreading a bad bundle.

### Negative

- CP upgrades still stop the management plane; there is no automatic CP HA to
  hide it (ADR-051 active-passive replication is design-only with manual fenced
  promotion).
- Rollback is slow and loses post-backup mutations; operators may find that
  worse than the old "swap the binary" habit (which was never safe).
- One-at-a-time with a 30-minute soak makes a 5-host rollout a multi-hour
  operation.
- `allow_workload_stop=false` means one stubborn VM can block an entire
  maintenance window.
- The N-1 CI lane doubles the test matrix for every release.

### Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Operator upgrades workers before the CP | Medium | High (incompatible dispatch) | CP refuses the order; `chvctl upgrade plan` shows the required order |
| A DB migration is not actually forward-only | Medium | High (restore required) | Expand/contract rule; schema-version gate; pre-upgrade backup; migration review |
| Old binary started against a newer schema | Low | Critical (corruption) | CP refuses when schema > supported; package/repo guidance; typed error |
| Drain aborts on a non-migratable VM, leaving a half-drained node | Medium | Medium | Cordon stays; already-migrated VMs stay; rollout blocked; explicit stop-workload option |
| Soak too short, a bad node is uncordoned | Medium | High (workload impact) | Configurable soak; health/metrics gates; canary VM optional |
| Rollback drill never tested | High | High (panic during incident) | Mandatory restore+reinstall drill in the qualification lane and once per release |
| Capacity check underestimates memory overhead | Medium | High (failed migrations/OOM) | Use configured memory + headroom; admission preflight; conservative `ha_reserve` |
| Mixed N/N-1 fleet persists indefinitely | Medium | Medium | Cluster reports `upgrade_in_progress`; release gate requires a completed rollout |
| CP host reboot takes the CP down mid-rollout | Medium | Medium | CP host upgraded last; management window; agents autonomous |

## Alternatives considered

| Alternative | Why rejected |
|---|---|
| In-place binary downgrade | The new schema may be unreadable by the old binary; package downgrades are not reliable; it silently corrupts data. Explicitly refused. |
| Workers first, then CP (forward compatibility) | Requires the old CP to understand new agents; that is N+1 support and doubles the matrix. CP-first with N-1 is the smaller claim. |
| Upgrade all hosts at once | Cluster-wide outage and no rollback boundary; loses the point of the program. |
| Drain by stopping VMs | Simple but is the outage the program exists to remove; allowed only with explicit `allow_workload_stop`. |
| Automatic CP HA/failover to avoid the management outage | Out of scope (ADR-030 §8, ADR-051); active-passive replication with manual fenced promotion is design-only (E14) and does not remove the upgrade outage. |
| Blue/green duplicate fleet | Doubles hardware for a 3–5 host SMB cluster and needs traffic cutover; disproportionate. |
| Transactional OS package upgrades as rollback | Does not cover the SQLite schema or the hypervisor/kernel state; rollback would still be restore + reinstall. |
| Per-node snapshot/restore of the whole host | Slow, storage-heavy, and does not address the database; backup of the CP is the real undo. |
| Skip the soak for speed | Trades a fast rollout for a latent bad node; the soak is the cheapest failure detector. |

## Implementation plan

Mapped to the program waves (brief §6). Rolling upgrade is part of Wave 5.

**Wave 0 — Version contract and matrix**

- Proto (additive): `version`, `api_version`, `protocol_version`,
  `feature_flags`, `build_id` in enrollment/inventory/dispatch handshakes.
- Generate the compatibility matrix per release; extend `compat.rs` to cover
  protocol/schema/feature flags and to return typed `VersionIncompatible`.
- Proposed migration (next free number): `node_component_versions`,
  `upgrade_runs`, `upgrade_node_steps`, `cluster_schema_version`.
- Pre-upgrade control-plane backup hook (ADR-051) wired into the upgrade entry
  point.

**Wave 2 — Drain and maintenance**

- `DrainNode` gains evacuation (ADR-033) instead of intent-only; `EnterMaintenance`
  becomes a step in the upgrade run, not a standalone intent.
- Drain preflight: capacity, quorum, migratability, in-flight operations.

**Wave 5 — Rollout engine**

- Proposed: `crates/chv-controlplane-service/src/upgrade.rs` (or `upgrade/`):
  a journaled, resumable run with the §4 state machine, one node at a time.
- `chvctl upgrade plan|start|status|abort`, `chvctl node upgrade`; WebUI
  upgrade view with per-node step and blocker.
- CP upgrade path: stop/backup/install/migrate/start/verify, with the
  schema-version gate.

**Wave 6 — Backup integration**

- The pre-upgrade control-plane backup is a hard gate; a missing/failed backup
  refuses the run (ADR-051).

**Wave 8 — Qualification**

- N-1 lane, full 3- and 5-host rollouts, drain aborts, failed-node stop,
  restore+reinstall drill, schema downgrade refusal.

## Qualification gates

Evidence artifacts under `docs/evidence/cluster-1.0/035-rolling-upgrade/`.

1. **Full 3-host rollout**: N-1 → N with running VMs; every VM migrates, no VM
   is stopped, per-VM blackout recorded (ADR-033); final fleet all N; cluster
   healthy; `upgrade_in_progress` cleared. The starting N-1 release MUST be a
   real release that contains E07/E09; a synthetic or unpublished N-1 is not
   evidence.
2. **Full 5-host rollout**: same, with one host at a time and soak; total
   duration and per-node duration recorded.
3. **N-1 compatibility**: CP N with agent N-1 passes a functional suite
   (create, start, stop, migrate, snapshot, inventory); CP N with agent N+1 is
   refused with `VersionIncompatible`; unknown version refused.
4. **Bootstrap upgrade**: from the last pre-cluster release, the stop-based
   path completes and the release notes claim no live evacuation. Attempting
   the steady-state N-1 path from that release MUST be refused with
   `BootstrapUpgradeRequired`.
5. **CP-first order**: attempting to upgrade a worker before the CP is refused
   by the plan/preflight with the required order. Worker-first is a refused
   negative test, not an "also tested" path.
6. **CP upgrade with VMs running**: stop/backup/migrate/start the CP; VMs keep
   running throughout; management outage measured; agents buffer and flush
   reports in order after restart.
7. **DB migration failure**: inject a failing migration; CP does not start;
   restore the pre-upgrade backup; CP starts on the previous bundle; measured
   RPO and downtime recorded.
8. **No downgrade**: start the old binary against the new schema; it refuses
   with a typed schema-version error and does not modify data.
9. **Drain abort**: a non-migratable VM (local disk/NAT) blocks the drain; the
   node stays cordoned; no next node is touched; with `allow_workload_stop=true`
   the VM is stopped, recorded, restarted after rejoin.
10. **Failed upgrade stops the rollout**: a node fails post-upgrade health; the
   run stops, the next node is untouched, the cluster reports
   `upgrade_failed`, and recovery is retry-or-remove.
11. **Quorum/capacity**: at 3 hosts, a second concurrent drain is refused; an
    insufficient-capacity drain is refused before any migration.
12. **Soak and uncordon**: a node that fails health during soak is not
    uncordoned; a healthy node is uncordoned only after the window.
13. **Rollback drill**: restore+reinstall on a lab cluster; every node returns
    to the previous version; the data-loss window is measured and matches the
    documented RPO.
14. **Crash resumption**: restart the CP mid-run; the run resumes at the
    recorded step without re-upgrading or skipping a node.

## Related documents

- [ADR-007 — Upgrade and Rollback Policy](007-upgrade-rollback.md) (amended for
  the cluster profile)
- [ADR-030 — Cluster Topology and Control-Plane Availability](030-cluster-topology-and-control-plane-availability.md)
- [ADR-031 — Shared-Storage Migration Substrate](031-shared-storage-migration-substrate.md)
- [ADR-033 — Live Migration on Shared Storage](033-live-migration-shared-storage.md)
- [ADR-034 — HA Fencing and Failure Recovery](034-ha-fencing-and-failure-recovery.md)
  (superseded by ADR-051)
- [ADR-051 — Active-Passive Control-Plane Replication](051-active-passive-control-plane-replication.md)
- [ADR-036 — Backup and Restore Architecture](036-backup-and-restore-architecture.md)
- [ADR-011 — Single-Node Control Plane with SQLite](011-single-node-controlplane.md)
- [`../../plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §4 D7, §6 Wave 5, §12
- [`../../DEPLOYMENT-ARCHITECTURE.md`](../../DEPLOYMENT-ARCHITECTURE.md) §6, §7
- [`../../release/PIPELINE.md`](../../release/PIPELINE.md) (version derivation,
  release packaging)
- `crates/chv-controlplane-service/src/compat.rs:1-80` (component matrix)
- `crates/chv-controlplane-service/src/lifecycle.rs` (`DrainNode`,
  `EnterMaintenance`, `ResumeNodeScheduling`)
- `crates/chv-controlplane-service/src/migration.rs` (migration preflight)
- `cmd/chv-controlplane/migrations/` (schema versions, currently `0072_*`)
- `VERSION`, `scripts/version.sh`, `rust-toolchain.toml`
- `docs/specs/cluster/rolling-upgrade-spec.md` (specification, same program)
