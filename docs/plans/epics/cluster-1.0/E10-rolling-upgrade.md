---
title: "E10 — Rolling upgrade and host evacuation"
labels:
  - p2
  - pre-production
program: cluster-1.0
wave: 5
depends_on:
  - E09
---

## 1. Summary

Make a cluster upgradable without taking the fleet down: CP-first upgrade,
N-1 agent compatibility, drain-by-live-migration, a durable per-node upgrade
state machine, and failure handling that stops the rollout instead of skipping
a broken host.

## 2. Goal

Upgrade a 3-node and a 5-node cluster from N-1 to N one host at a time, with
each host evacuated by live migration, no VM lost, and a version refusal that
is explicit rather than a runtime surprise.

## 3. Scope

- Machine-readable compatibility matrix (release pairs + feature tokens).
- Handshake recording and refusal at enrollment/inventory.
- CP-first upgrade order and documented procedure. Worker-first is refused, not
  tested as a passing path.
- First upgrade from a pre-cluster release is a **stop-based bootstrap**
  (`BootstrapUpgradeRequired`); the N-1 live rule starts from the first release
  that ships E07+E09 (D-CL11).
- Durable per-node upgrade state (`pending → evacuating → upgrading →
  verifying → done|failed`).
- Downgrade prohibition and store high-water mark.
- Rollback = restore-from-backup plus reinstall, documented.

## 4. Non-goals

- Control-plane HA/failover or multi-CP upgrades (ADR-011 as amended by
  ADR-051; active-passive replication is E14 and adds no second serving
  control plane).
- Automatic package download/signing (release pipeline).
- Cross-major upgrades.
- Changing Cloud Hypervisor or guest compatibility.

## 5. Dependencies

- E09 (evacuation uses live migration). E07 for storage-class skew.
- E00 for the cluster-capable packaging baseline. The pre-cluster → cluster
  transition uses the stop-based bootstrap, and live evacuation is claimed only
  from the first release shipping E07+E09.

## 6. Design

The matrix is the single source for refusal, CI, and support docs; a
hand-maintained second table is a review defect. Feature tokens are
negotiated as the intersection of agent advertisement, CP permission, and
operator enablement — absence refuses before journaling, never a silent
fallback.

Upgrade order is control plane first, then agents one host at a time. Every
migration is forward-only and additive for the N-1 window. A failed host
blocks the rollout. The compatible pair is `CP_N ↔ agent_N-1`; `CP_N-1 ↔
agent_N` (worker-first) is refused. The **first** transition from a pre-cluster
release is stop-based: all VMs stopped, the CP and agents upgraded, then VMs
started; attempting the steady-state path there returns
`BootstrapUpgradeRequired` (D-CL11).

### Files and crates

- `crates/chv-controlplane-service/src/compat.rs`
- `crates/chv-agent-core/src/agent_server.rs` (handshake send)
- `cmd/chvctl/src/compat.rs`
- `docs/examples/compat.toml`
- `cmd/chv-controlplane/src/bootstrap.rs` (store high-water mark)
- `proposed: crates/chv-controlplane-service/src/upgrade.rs` (state machine)
- `proposed: cmd/chv-controlplane/migrations/<next-free>_upgrade_state.sql`
  (assign the next free number at implementation; `0063`/`0064` from the
  transition plan are already used)
- `proposed: docs/operations/cluster-upgrade.md`

## 7. Work breakdown

1. Extend `compat.toml` with release pairs, feature rows, schema version.
2. Parse/validate matrix at boot; refuse an unparseable file.
3. Record handshakes; evaluate on change; stale-handshake refusal.
4. Per-node upgrade state machine + evacuation via E09 drain.
5. High-water mark and downgrade refusal.
6. CLI/UI upgrade status and support-matrix rendering.
7. Documented procedure + rollback.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `VERSION_INCOMPATIBLE` | Pair absent/refused or major schema mismatch | `FailedPrecondition`, 409 |
| `FEATURE_UNAVAILABLE` | Required token absent on CP, agent, or operator | `Unimplemented`, 501 |
| `DOWNGRADE_UNSUPPORTED` | Version below recorded high-water mark | `FailedPrecondition`, 409 |
| `EVACUATION_INCOMPLETE` | Host not empty when upgrade would start | `FailedPrecondition`, 409 |
| `UPGRADE_HOST_FAILED` | Package/start/verify failed on a host | `Internal`, 500 |
| `BootstrapUpgradeRequired` | A pre-cluster → cluster upgrade was attempted through the live rolling path | `FailedPrecondition`, 409 |

All are terminal for that step; `EVACUATION_INCOMPLETE` is retried by the
operator after fixing the workload set, never by the rollout automatically.

## 9. Tests and evidence

- Unit: matrix parse, pair evaluation, token intersection, high-water mark,
  state-machine transitions.
- Integration: N-1 handshake accepted, N-2 refused, worker-first refused,
  downgrade refused, feature token disappearing invalidates new eligibility but
  not running work.
- Integration: a pre-cluster fleet upgrade returns `BootstrapUpgradeRequired`
  on the live path and succeeds through the documented stop-based bootstrap.
- 3-node lane: full rolling upgrade with live evacuation of a running VM.
- 5-node lane: upgrade with one host failing mid-rollout; rollout stops, the
  cluster stays on the mixed version, and no VM is lost.
- Evidence (proposed): `docs/evidence/cluster-1.0/E10-rolling-upgrade.md` with version
  transitions, evacuation timings, and the failure-stop transcript.

## 10. Risks and rollback

- Risk: DB migration lands before agents understand it. Mitigation: CP-first
  order and additive migrations; N-1 read/write test.
- Risk: partial rollout strands a host. Mitigation: durable state machine and
  explicit failed state; no skip-and-continue.
- Rollback: restore-from-backup + reinstall. There is no down migration and
  none may be invented here.

## 11. References

- `docs/specs/adr/035-rolling-upgrade-and-cluster-compatibility.md`
- `docs/specs/adr/014-*` (API evolution)
- `docs/specs/cluster/rolling-upgrade-spec.md`
- `docs/specs/contracts/chv-cluster-compatibility-matrix-v1.md` (§3, §7)
- `docs/release/PIPELINE.md` (version derivation, packaging)

**No capability claim.** "Rolling upgrade" is claimed only after the 3- and
5-node runs; until then the support matrix marks it preview.
