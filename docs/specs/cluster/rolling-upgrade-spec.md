# Rolling Upgrade Spec

**Status:** Proposed — 2026-12-08
**Owner:** `chv-controlplane-service` (rollout orchestrator, compatibility gate) and release/packaging (`packaging/nfpm/*`, `scripts/install.sh`)
**Authority:** [ADR-011](../adr/011-single-node-controlplane.md) (forward-only migrations), [ADR-029](../adr/029-multi-host-dispatch.md) (identities/endpoints during rotation); new ADR-035 `docs/specs/adr/035-rolling-upgrade-and-cluster-compatibility.md` (Proposed)

**Program:** [`docs/plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §D8 (Wave 5).
**Contract:** proposed [`chv-cluster-compatibility-matrix-v1`](../contracts/chv-cluster-compatibility-matrix-v1.md).
**Baseline:** package upgrade is [CI-VERIFIED], downgrade unsupported, and
`SystemdNodeUpgrader` was deleted as dead code (PR #213) —
`docs/DEPLOYMENT-ARCHITECTURE.md` §6. This spec defines the replacement; it does
not resurrect the deleted stack by name.

## 1. Purpose

Upgrade every host and the control plane to a new CHV release without dropping
VMs, one host at a time: drain via live migration, upgrade packages, reboot,
rejoin, uncordon. Define the version-compatibility window (N-1 agents), the
control-plane order, and what happens when a host upgrade fails.

## 2. Scope

- Per-host upgrade sequence and its preconditions.
- Control-plane upgrade order (CP first) and N-1 compatibility.
- Version handshake, compatibility gate, and DB migration forward-compatibility.
- No-downgrade policy and restore-based rollback.
- Failure handling: failed host upgrade, stuck drain, migration failure, partial
  fleet.
- Maintenance windows, operator runbook, observability.

## 3. Non-goals

- Downgrade. Not supported (DEPLOYMENT-ARCHITECTURE §6).
- One-step bundle upgrade/rollback (ADR-007's model) — not implemented, not
  claimed here.
- Upgrading multiple hosts concurrently. `max_unavailable = 1` in v1.
- Upgrading the hypervisor binary and CHV together as an atomic unit; the
  qualified Cloud Hypervisor pin is part of the release, and changing it is a
  separate re-qualification (DEPLOYMENT-ARCHITECTURE §7, #448), not a rolling
  upgrade feature.
- Live-upgrading `chv-agent` without stopping it. The agent restarts; VMs run.
- Live-upgrading `chv-stord`/`chv-nwd` without a restart; the daemons restart
  under supervision (brief §D8 "reboot" may be a package/service restart when
  no kernel change is required — see §5.4).
- Zero-downtime control-plane upgrade. The management plane has a short outage;
  VMs are unaffected.

## 4. Terminology

| Term | Meaning |
|---|---|
| Rollout | One upgrade of the whole cluster to a target release. |
| Host upgrade | One host's drain→upgrade→rejoin cycle. |
| N-1 | The previous minor release; also the compatibility floor for agents during a rollout. |
| Compatibility gate | Startup check `crates/chv-controlplane-service/src/compat.rs`, opt-in `CHV_COMPAT_MATRIX_PATH`, fail-closed. |
| Maintenance window | Operator-declared interval in which a rollout may run and a host may reboot. |
| Uncordon | Return a host to schedulable after a successful upgrade. |
| Blocked | A rollout/host state that requires an operator decision; never auto-advanced. |

## 5. Architecture

### 5.1 Preconditions (rollout start)

1. Cluster `Ready` (not `Partitioned`), every node inventory fresh.
2. Membership quorum healthy; no migration/restore in progress. Membership
   quorum is not CP replication/promotion quorum (ADR-051); the CP promotion
   path is manual and fenced.
3. No in-flight migration, backup, restore, or volume operation.
4. Target release artifacts available and digest/signature verified (see §10).
5. Compatibility matrix declares `CP_target ↔ agent_N-1` support; otherwise
   the rollout is refused before it starts (`UPGRADE_INCOMPATIBLE_MATRIX`).
   `CP_N-1 ↔ agent_target` is **not** required: worker-first is refused. The
   bootstrap upgrade from a pre-cluster release uses the stop-based exception
   (D-CL11) and does not claim live evacuation.
6. HA-lite host fencing/automatic VM restart is superseded (ADR-051/E14) and
   not required. For a host running the passive CP replication peer, the rollout
   records the replication generation/state and expects fail-closed
   `restore_required` on skew until the upgraded active CP re-establishes a
   compatible generation.
7. A fresh CP backup exists (§11, and [backup spec](backup-restore-spec.md)).

### 5.2 Per-host cycle

```text
 Select host (deterministic order, §5.3)
   │
   ├─ 1. cordon (no new placements)
   ├─ 2. drain: live-migrate every eligible VM
   │        blocked VM → STOP and report (operator decision), never silent
   ├─ 3. verify host has zero running VMs and zero active volume attachments
   ├─ 4. maintenance mode
   ├─ 5. upgrade packages (no service restart yet)
   ├─ 6. restart daemons; reboot only if the release requires a kernel/unit change
   ├─ 7. rejoin: agent enrolls/rotates if needed, reports inventory + versions
   ├─ 8. compatibility + health verification (§5.5)
   ├─ 9. exit maintenance, uncordon
   └─ 10. next host
```

Step 2 uses the shared-storage live path ([live-migration spec](live-migration-cluster-spec.md)).
A VM that cannot live-migrate (local disk, NAT, qcow2, non-shared memory) blocks
the drain. The operator may: skip the host, move the VM offline, or approve a
stop (`--allow-workload-stop`), which is recorded per VM in the rollout evidence.

### 5.3 Host order

Deterministic: control plane host last (it is the orchestrator), then nodes by
`node_id` ascending, with any passive control-plane replication peer recorded
in the rollout journal. Historical HA-group deferral is superseded by
ADR-051. No randomization; the order is persisted in the
rollout record and reproducible.

Rationale for CP-last: the CP must run the rollout. CP-first is the *release*
order for the software (§5.6); CP-last is the *host* order for the cycle.

### 5.4 Reboot vs service restart

- Kernel, systemd unit, or device-cgroup changes require a reboot.
- Package-only changes (agent/stord/nwd binaries, config defaults) may use a
  service restart with the same drain guarantees; the release notes declare
  which is required.
- A reboot is a stop of all CHV daemons on the host; VMs are already drained.
  Cloud Hypervisor processes are not expected to survive a host reboot; the
  drain is what protects them.

### 5.5 Rejoin verification

1. Agent starts, presents `node-client` identity, reports inventory with
   `agent_version`, `chv_stord_version`, `chv_nwd_version`,
   `cloud_hypervisor_version`, `host_bundle_version` (`ServiceVersions`,
   `proto/controlplane/control-plane-node.proto:62-69`).
2. CP compares versions to the target and to the compatibility matrix; a
   mismatch is a refusal to uncordon (`UPGRADE_VERSION_MISMATCH`), not a warning.
3. Storage/network realizations re-converge: the node reports its exports
   ([NFS spec](nfs-shared-storage-spec.md)) and networks
   ([VLAN spec](cluster-network-vlan-spec.md)); `unknown` is not `ready`.
4. A smoke check runs: create/destroy a throwaway volume on each storage class,
   apply a no-op network, dispatch a read-only VM list. Failure blocks uncordon.
5. Only then is the host `Ready` and schedulable.

### 5.6 Control-plane upgrade order

Recommended (brief §11 q8): **CP first, then agents**, with N-1 compatibility
(CP N ↔ agent N-1) proven. The reverse direction is not supported and is not
tested as a passing path.

- Upgrade the CP package, run DB migrations, restart the CP.
- During the CP restart, agents keep running VMs and queue telemetry
  (ADR-011/ADR-003). Management writes are unavailable (seconds to a few
  minutes).
- The new CP MUST accept N-1 agents: the compatibility gate refuses to start if
  the matrix does not include the current fleet's versions.
- After the CP is healthy, roll hosts.
- Worker-first (agents before the CP) is **refused**, not an alternative. The
  first upgrade from a pre-cluster release is the documented stop-based
  bootstrap (D-CL11).

### 5.7 Version handshake

- Every agent reports its component versions on enrollment and every inventory
  cycle.
- The CP maintains `node_versions` (existing) and a derived `compat_state` per
  node: `ok`, `n-1`, `unsupported`.
- `unsupported` nodes are not schedulable; the CP refuses dispatch to them with
  `UPGRADE_AGENT_UNSUPPORTED`.
- The agent refuses a CP whose protocol/API version it does not support
  (`CP_VERSION_UNSUPPORTED`), so a too-new CP cannot silently mis-drive an old
  agent.
- Protocol version is explicit in the handshake (Proposed
  `protocol_version` field), not inferred from binary version strings.

### 5.8 DB migration forward-compatibility

- Migrations are forward-only (ADR-011). During a CP-first rollout, the new CP
  runs migrations before old agents are upgraded.
- Migrations MUST be additive for the N-1 window: no column drop, no rename, no
  NOT NULL without a default, no constraint that an N-1 writer violates.
- Destructive migrations are deferred to the release *after* the N-1 window
  closes, and are listed in the compatibility matrix.
- A migration that cannot be made additive blocks the release; the fallback is a
  maintenance-window upgrade with all agents stopped, explicitly approved.

### 5.9 E03 access-mode network compatibility

E03 (ADR-032, migration `0089_network_vlan_fields.sql`) is additive for the
N-1 window: new nullable/defaulted columns, no rename, no drop, no NOT NULL
without a default. A CP upgraded before its agents can commit access-mode
network intent, but an N-1 nwd does not understand the new `TopologySpec`
fields and must not be asked to realize it.

- `network.vlan.enabled` is default-off, so an N-1 agent cannot be driven into
  access mode by an upgraded CP unless the operator enables the gate.
- The inventory advertises `vlan-access` and `vlan-uplink:<name>` only when the
  gate is enabled, an uplink is declared, and the host kernel proves 8021q VLAN
  support (read-only module/sysfs/config probe, fail closed). Placement
  therefore refuses an access-mode request on a node whose agent has not
  advertised the capability, instead of committing intent the agent cannot
  apply. Migration preflight also requires `vlan-access` on both hosts, and nwd
  refuses a tagged topology pre-staging with `VLAN_UNSUPPORTED` if support is
  unproven (#1398).
- A CP-first upgrade must not strand legacy bridge networks. An N-1 agent
  persists an empty `network_capabilities` list and realizes only the
  historical bridge datapath. Placement reads an empty list as "legacy: bridge
  only" and additionally requires the network row to be genuinely
  legacy-compatible: class `bridge` (or unclassed), `dhcp_mode` `chv`/NULL,
  MTU 1500/NULL, role `tenant`/NULL, not migratable, no `l2_segment_id`, no
  VLAN, and no uplink. A bridge row carrying post-E03 intent (for example
  `dhcp_mode = external` or MTU 9000) is refused on an empty-capability node,
  because the old agent ignores those fields and would run CHV DHCP or the
  wrong MTU/role. `vlan-access` and a named uplink remain fail-closed until
  the agent advertises them; a non-empty list is binding for every class.
- During a mixed-version window, do not enable `network.vlan` fleet-wide until
  every agent is upgraded. Create/update access-mode networks only on
  target-version nodes.
- Pre-E03 rows keep the safe host-local defaults (`migratable = 0`,
  `dhcp_mode = 'chv'`). A VM on such a network loses live-migration
  eligibility until the network is given a shared L2 identity; the refusal is
  actionable (`MIGRATION_UNSUPPORTED_NETWORK`), not a silent degradation.
- There is no downgrade path that understands `vlan_id`: rollback follows §13
  (restore the pre-rollout CP DB and reinstall the previous release), and the
  compatibility matrix must record that an old CP/agent pair cannot express an
  access-mode network.

## 6. State machines

### 6.1 Rollout

```text
 Planned ──start──► Running ──all hosts ok──► Completed
    │                 │  │
    │                 │  └─ host failed ──► Blocked ──operator──► Running
    │                 │                                   └──────► Aborted
    │                 └─ window closed ──► Paused ──resume──► Running
    └─ precondition fail ──► Refused
```

`Blocked` never auto-advances. `Aborted` leaves the fleet at mixed versions and
requires a documented recovery (§9.4).

### 6.2 Host upgrade

```text
 Selected ─► Cordoned ─► Draining ─► Drained ─► Maintenance
                 ▲          │ blocked              │
                 │          ▼                      ▼
                 └────── DrainBlocked         Upgrading ──fail──► HostFailed
                                                  │ ok
                                                  ▼
                                              Rejoining ──fail──► HostFailed
                                                  │ ok
                                                  ▼
                                              Uncordoned ──► Done
```

`DrainBlocked` and `HostFailed` are terminal until an operator acts; the rollout
does not skip to the next host (brief §D8: a failed host upgrade blocks the
rollout; no "skip and continue").

## 7. API and proto surface

Proposed (numbering in `chv-cluster-api-v1` / compatibility contract):

| RPC / field | Purpose |
|---|---|
| `CreateUpgradePlan(target_version, host_order?, window?)` | Validates preconditions, persists the plan, returns the ordered host list and refusals. |
| `StartUpgradePlan(plan_id)` | Begins the rollout; idempotent. |
| `GetUpgradeStatus(plan_id)` | Per-host state, current step, blocked reasons, versions. |
| `PauseUpgradePlan` / `ResumeUpgradePlan` | Window control; pause only between hosts. |
| `AbortUpgradePlan` | Only before a host has entered `Upgrading`; after that, abort = stop after the current host. |
| `RetryHostUpgrade(plan_id, node_id)` | After operator repair; re-runs from `Cordoned`. |
| `UpgradePlan.host_state` (Proposed) | `selected/cordoned/draining/drained/maintenance/upgrading/rejoining/uncordoned/failed/blocked`. |
| `UpgradePlan.evidence` (Proposed) | target/detected versions, per-VM drain outcome, migration ids, timings. |

`chvctl upgrade plan|start|status|pause|resume|abort|retry`. This replaces the
removed `/v1/upgrades` surface (removed in #427 because routes were never
registered); the new surface MUST register routes and ship contract tests.

## 8. Data model

- `upgrade_plans(plan_id, target_version, from_version, host_order_json,
  window_start, window_end, state, created_by, created_at)`.
- `upgrade_hosts(plan_id, node_id, ordinal, state, from_version, to_version,
  drain_started_at, drained_at, upgrade_started_at, rejoined_at, uncordoned_at,
  blocked_reason, evidence_json)`.
- `upgrade_events(event_id, plan_id, node_id, kind, detail_json, created_at)`.
- `node_versions` (existing) remains the observed version history; the plan
  table is intent.
- `compat_matrix` is a file artifact loaded at CP startup
  (`CHV_COMPAT_MATRIX_PATH`, `compat.rs`), not a DB table; the plan records the
  matrix digest it validated against.

## 9. Failure modes and recovery

### 9.1 Host upgrade fails (package/restart/rejoin)

`HostFailed`; rollout `Blocked`. The host stays in maintenance, VMs remain
elsewhere. Operator fixes (roll forward to target, or restore the previous
package on that host) and calls `RetryHostUpgrade`. The rollout does not
continue automatically because a failed host may indicate a systemic release
problem.

### 9.2 Stuck drain

A VM that will not migrate: `DrainBlocked` with per-VM reasons. If the migration
is stuck (not just refused), the migration reaper eventually fails it and the
drain reports the failure. Operator cancels/repairs, then retries the drain.
There is no "force drain" that deletes VMs; `--allow-workload-stop` stops them
with explicit per-VM acknowledgement.

### 9.3 Migration failure during drain

The VM stays on the source host (pre-cutover rollback) or is `NeedsAttention`
(post-cutover, [live-migration spec](live-migration-cluster-spec.md) §9). The
host upgrade does not proceed until every VM is either elsewhere or explicitly
stopped. A post-cutover `NeedsAttention` VM is an incident; the rollout pauses.

### 9.4 Partial fleet / abort

Mixed versions are supported only inside the N-1 window. After `AbortUpgradePlan`:

- Hosts already upgraded stay on the target; remaining hosts stay on N-1.
- The CP must accept the mixed fleet (it already does, or it would not have
  started).
- The operator either completes later or restores the upgraded hosts from the
  pre-rollout backup (§11). Reverting a host by package downgrade is **not**
  supported.

### 9.5 CP upgrade fails

If the new CP cannot start (migration failure, compat gate refusal), restore the
pre-upgrade CP backup and previous package. Agents continue running VMs during
the outage. Because migrations are forward-only, the DB may be newer than the
old binary; the backup is the only safe revert, which is why §5.1(7) requires
it.

### 9.6 Window closes mid-rollout

`Paused` between hosts. An in-progress host cycle is allowed to finish or fail;
the rollout never stops mid-drain with a VM paused. `Resume` re-validates
preconditions before continuing.

## 10. Security

- **Artifact integrity:** packages MUST be verified against the release
  checksums/signature before install. Package signing is not yet implemented
  (DEPLOYMENT-ARCHITECTURE §5 UC-2 "no package signing yet"); until it is, the
  rollout refuses an unverified artifact only if the operator supplies a digest
  policy, otherwise it records the digest and discloses the gap. This is not a
  silent trust.
- **Credential continuity:** the encryption key (`/etc/chv/encryption.key`) is
  never regenerated by an upgrade; a host that loses it cannot decrypt stored
  credentials and must be re-provisioned.
- **Certificate rotation:** an upgrade does not rotate node identities.
  Rotation is the separate ADR-029 flow and bumps
  `agent_endpoint_generation`; a rollout MUST tolerate an in-flight rotation.
- **Downgrade attack:** an operator cannot install an older package through the
  rollout API; the target version must be ≥ the current fleet minimum and must
  be in the compatibility matrix.
- **Package scripts** run as root; they are part of the trusted artifact. The
  rollout does not run arbitrary operator scripts on hosts.

## 11. Observability

| Metric (Proposed) | Type | Labels |
|---|---|---|
| `chv_upgrade_plan_state` | gauge | `state` |
| `chv_upgrade_host_state` | gauge | `node_id`, `state` |
| `chv_upgrade_host_duration_seconds` | histogram | `phase` |
| `chv_upgrade_blocked_total` | counter | `reason` |
| `chv_node_version_info` | gauge | `node_id`, `component`, `version` |
| `chv_drain_duration_seconds` | histogram | `node_id` |
| `chv_drain_blocked_vms` | gauge | `node_id` |

Logs: one event per host state transition with `plan_id`, `node_id`,
from/to version, and per-VM drain outcome. Alerts: rollout `Blocked` > 15 min;
any host `HostFailed`; version drift outside the matrix; CP outage during a
rollout.

## 12. Performance and SLO

- One host at a time. Host cycle: drain (bounded by live-migration SLOs) +
  package install + restart/reboot + rejoin ≤ `upgrade.host_budget` (default
  30 min) for a host with ≤ 20 VMs. Exceeding the budget raises a warning, not a
  failure.
- Control-plane outage during its own upgrade: ≤ 5 min p95; management writes
  unavailable, VMs unaffected.
- Fleet of 5 hosts completes within one maintenance window of 4 h (default);
  the rollout estimates and reports the projected finish.
- No VM downtime beyond live-migration blackout for eligible VMs; stopped VMs
  are explicit.

## 13. Rollback

There is no binary downgrade in v1. The supported rollback is:

1. Stop the rollout.
2. Restore the pre-rollout CP DB + certificate bundle
   ([control-plane spec](cluster-control-plane-spec.md) §12.2).
3. Reinstall the previous release packages on affected hosts (fresh install
   path with preserved data, not a downgrade script).
4. Re-enroll/rejoin hosts as needed; verify against the compatibility matrix.

Rollback is a maintenance-window operation with management-plane downtime. It is
tested once per release in qualification (§14, item 6). "Rollback via restore"
is the only claim; per-host instant rollback is not.

## 14. Qualification

1. 3-node and 5-node lanes: full rollout from N-1 to target with VMs running;
   every eligible VM live-migrated; zero VM loss; zero data-integrity failures.
2. Negative: incompatible matrix refused at plan creation; failed host upgrade
   blocks the rollout; stuck drain produces per-VM reasons; abort leaves a
   documented mixed fleet.
3. N-1 matrix: CP target with N-1 agents, and CP N-1 with target agents; both
   pass a create/start/stop/console smoke.
4. DB migration forward-compat: an N-1 agent writes before/after the new CP
   migrates; no constraint violation, no data loss.
5. CP upgrade outage measured; agents queue and flush without duplication.
6. Rollback drill: restore pre-rollout backup + previous packages within the
   documented window.
7. Evidence under `docs/evidence/cluster-1.0/` with versions, host count, and
   the per-host timeline.

## 15. Open questions

1. Package signing: ship signatures before cluster-1.0, or disclose the gap for
   one more release?
2. Should host order be operator-selectable (e.g., upgrade the least-loaded
   first), or fixed deterministic order as proposed?
3. Is a canary host (upgrade one, soak 24 h, then the rest) part of v1 or a
   later refinement?
4. Can the CP be upgraded without downtime by a brief read-only mode, or is the
   short outage acceptable permanently?
5. How long is the N-1 window — one minor release, or a time-based support
   window?
6. Do we ever support downgrade for a security rollback, and with what DB
   strategy?
7. Should `chvctl upgrade` be reintroduced under the same name, given it was
   removed as a dead surface?
