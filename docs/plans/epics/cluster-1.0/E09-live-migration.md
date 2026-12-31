---
title: "E09 — Live migration v1 (shared storage)"
labels:
  - p1
  - pre-production
program: cluster-1.0
wave: 5
depends_on:
  - E01
  - E02
  - E03
  - E05
  - E07
---

## 1. Summary

Deliver shared-storage, memory-only live migration end to end: preflight with
typed refusals, tap pre-creation, the migration phase machine, measured
blackout, cutover with placement commit, rollback, and the API/CLI/UI surface.

## 2. Goal

A migratable VM moves between two hosts on the same NFS export with a measured
blackout and no disk transfer, and any unmet precondition is refused before
journaling with a code the operator can act on.

## 3. Scope

- Migration request with explicit `mode=shared_storage_memory`.
- Preflight across both agents, side-effect free and idempotent.
- Durable `migration_intent` before `send_migration`; CP pre-commits
  `handoff_prepared` at `E+1`.
- Destination definition **standby (created, not booted)**, tap pre-create, GARP
  after cutover.
- Phase machine, cutover at successful `send_migration`, activation deadline.
- Rollback only before `send_migration`; no source resume afterwards.
- Progress, blackout histogram, refusal metrics.

## 4. Non-goals

- Local-storage block migration; #394 is out of scope.
- Post-copy, multi-VM batch, cross-cluster migration.
- Disk pre-copy (ADR-012 pause-first remains the fallback).
- Out of scope: changing the stord disk-migration channel (already mTLS),
  multi-connection/timeout tuning (#1247), or post-copy. Native TLS for the
  Cloud Hypervisor `tcp:` memory stream is governed by
  [ADR-056](../../../specs/adr/056-migration-memory-stream-tls.md) (implemented
  fail-closed in #1246; unqualified); shared migration still requires unconditional network isolation
  (an exclusive migration VLAN or an operator tunnel, D-CL7), which TLS does
  not replace. `unix:` same-node migration is unchanged.

## 5. Dependencies

- E01 transport, E02 drain/placement, E03 VLAN/tap, E05 placement record,
  E07 NFS/raw/lease.

## 6. Design

> reuse `send_migration`/`receive_migration`; do not reimplement Cloud
> Hypervisor migration; #394 is out of scope.

The CP performs preflight against fresh observations from both nodes, then
journals the migration and pre-commits a `handoff_prepared` grant at `E+1` for
every volume. The destination VM definition is created **standby (created, not
booted)** with identical disk paths, MACs, CPU features, device topology,
`direct=true`, and `memory.shared=true`. Disk bytes never move: the destination
holds a standby no-write open of the same raw file on the same export while the
source keeps the write lease at epoch `E`.

The source agent persists `migration_intent` **before** invoking
`send_migration` on the still-running source. Cloud Hypervisor pre-copies
memory, pauses the source for the final round, and, on success, the receiver is
already resuming (`crates/chv-agent-core/src/migration.rs:142`). That success is
the cutover point; the destination then activates `E+1` within 60 s and the CP
commits placement. The source is **never** resumed after `send_migration` has
been invoked. `Completed` requires both activation and placement commit.

A failure before `send_migration` rolls back to the source. A failure at or after
it is `NeedsAttention`, not a rollback: the reaper sets
`reaper_resume_state = blocked` and the operator follows the runbook.

### Files and crates

- `crates/chv-controlplane-service/src/orchestrator.rs`
- `crates/chv-controlplane-service/src/migration_reaper.rs`
- `crates/chv-agent-core/src/agent_server.rs` (migration RPCs)
- `crates/chv-agent-runtime-ch/src/process.rs` (`send_migration`,
  `receive_migration`)
- `crates/chv-nwd-core/src/**` (tap pre-create, `SendGratuitousArp`)
- `proto/controlplane/control-plane-node.proto` (`MigrateVmRequest`,
  `MigrationPhase`, `CancelMigration`)
- `crates/chv-webui-bff/src/handlers/migrations.rs`,
  `crates/chv-webui-bff/src/handlers/vms.rs` (`target_node_id`,
  `pause_first`)
- `cmd/chvctl/src/**`
- `proposed: docs/specs/cluster/live-migration-cluster-spec.md` addendum

## 7. Work breakdown

1. Request shape + `mode` validation + generation fence
   (`mode` present → `shared_storage_memory`; absent → legacy `local_precopy`).
2. Preflight checks and the contract §5.1 refusal registry (storage, image,
   O_DIRECT, network, CPU, memory, capacity, in-flight, anti-affinity).
3. Durable `migration_intent` write, `handoff_prepared(E+1)` commit,
   destination standby create + tap pre-create.
4. Phase machine wiring onto existing CH migration; cutover at successful
   `send_migration`; activation deadline and placement commit.
5. Rollback only before `send_migration`; `NeedsAttention` + blocked resume
   after; cancellation.
6. GARP, blackout measurement, SLO metrics.
7. CLI/UI and refusal rendering.

## 8. Error handling

Preflight refusals — all `FAILED_PRECONDITION`, 409, never retried by the
reaper; the normative registry is
`docs/specs/contracts/chv-live-migration-v1.md` §5.1, and a code not in it MUST
NOT be used: `MIGRATION_UNSUPPORTED_LOCAL_STORAGE`,
`MIGRATION_UNSUPPORTED_QCOW2`, `MIGRATION_DISK_BUFFERED_IO`,
`MIGRATION_UNSUPPORTED_NETWORK`, `MIGRATION_UNSUPPORTED_NAT`,
`MIGRATION_CPU_INCOMPATIBLE`, `MIGRATION_MEMORY_NOT_SHARED`,
`MIGRATION_DEST_PATH_MISMATCH`, `MIGRATION_DEST_CAPACITY`,
`MIGRATION_IN_PROGRESS`, `MIGRATION_NETWORK_UNISOLATED`,
`MIGRATION_LEASE_CONFLICT`, `MIGRATION_PAUSE_FIRST_UNSUPPORTED`,
`MIGRATION_VM_UNHEALTHY`, `MIGRATION_SEED_LOCAL`,
`MIGRATION_ANTI_AFFINITY`, `MIGRATION_DEST_CONFLICT`,
`MIGRATION_TLS_UNSUPPORTED`, `MIGRATION_TLS_MATERIAL_MISSING`,
`MIGRATION_TLS_MATERIAL_INVALID`, `MIGRATION_TLS_MATERIAL_EXPIRED`,
`MIGRATION_TLS_TRUST_MISMATCH`.

Runtime: `MIGRATION_PRECONDITION_FAILED` (re-preflight),
`MIGRATION_DEST_UNREACHABLE` / `MIGRATION_SOURCE_UNREACHABLE` (bounded),
`MIGRATION_ACTIVATION_FAILED` (no rollback, `NeedsAttention`),
`MIGRATION_DID_NOT_CONVERGE` (pre-copy cap),
`MIGRATION_CUTOVER_UNKNOWN` (in-doubt; never mapped to success),
`MIGRATION_TLS_HANDSHAKE_FAILED` (only with observed source-running proof;
otherwise ambiguous/no-source-resume; never a plaintext retry).

## 9. Tests and evidence

- Unit: preflight matrix per code, phase guards, generation fence, blackout
  math, rollback selection, intent-before-send ordering.
- Integration: preflight pass/refuse; destination crashes pre-cutover →
  rollback; **failure after `send_migration` → `NeedsAttention`, no source
  resume, even across a CP restart**; cancel is idempotent. Kill the CP
  immediately after cutover and assert `reaper_resume_state = blocked`.
- Integration: a `pause_first=true` request with
  `mode=shared_storage_memory` is refused with
  `MIGRATION_PAUSE_FIRST_UNSUPPORTED`; an absent `mode` still runs the legacy
  pause-first path.
- 3-node lane: 100 consecutive migrations under CPU/memory/network/disk load,
  zero integrity failures, blackout p99 ≤ 5 s (target ≤ 1 s) measured on the
  host timeline with `blackout_clock_verified`.
- 5-node lane: same 100-migration run plus a concurrent drain and a network
  partition during preflight.
- Evidence (proposed): `docs/evidence/cluster-1.0/E09-live-migration.md` with the run
  matrix, blackout percentiles, and rollback results.
- Native TLS qualification (ADR-056 / issue #1246; implementation landed, qualification pending): packet capture
  at a point where plaintext would be visible absent TLS shows TLS records and
  no plaintext guest memory; missing/invalid/expired material is refused before
  journaling/`migration_intent`; mismatched CA fails the handshake with the
  source `Running`/resumable and attributable logs; rotation during an in-flight
  migration leaves its pinned snapshot intact; `unix:` unchanged; D-CL7 still
  enforced. Cover `shared_storage_memory` and `local_precopy` `tcp:` paths
  separately; shared-storage evidence does not qualify `local_precopy`, and
  absent separate `local_precopy` evidence keeps that path explicitly
  unqualified/blocked. Evidence goes under `docs/evidence/`; keep #1246 open
  without it.
  - **2026-12-31 scope note (approved and effective 2026-12-31):** the
    [approved issue #1399 Core `local_precopy` limitation and Q1/W1.3 scope
    disposition](../../2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)
    (approved by maintainer `senolcolak`,
    [decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078))
    records Core-managed pause-first `local_precopy` as out of current
    Core-managed qualification scope and tracks `local_precopy` `tcp:` separately
    as unqualified/blocked with no encrypted-migration claim, not a shared-storage
    prerequisite; the authoritative ADR-056 §11 / cluster spec §14 item 6 /
    contract §3.5/§11 item 6 amendments are recorded in the 2026-12-31 docs PR.
    `#1246` closure no longer requires the separate `local_precopy` evidence under
    this accepted limitation but remains open/unqualified until its other gates
    pass; open follow-up #1416 tracks the `receiver_url` CLI/BFF carrier. This
    historical/current acceptance requirement is preserved as of its date and does
    not rewrite historical evidence; `unix:` unchanged is satisfied by existing
    automated/legacy regression evidence, not a Core-managed full-stack leg.

### 9.1 Lane split (E09-lab vs E09-qual)

The program is delivered in two lanes so the functional work is not blocked on
hardware:

- **E09-lab** (this phase): the two-node nested-KVM lab on a real NFS export and
  a dedicated migration tunnel. It proves the phase machine, the
  `handoff_prepared` → pause → activate handoff, standby create + `direct=true`
  + `memory.shared=true`, dual dispatch, cutover bookkeeping, `NeedsAttention`
  after `send_migration`, and the no-source-resume rule. It claims **no**
  blackout SLO and **no** multi-host qualification.
- **E09-qual** (after E03): the 3- and 5-node lanes, the 100-migration runs, the
  blackout p99 claims, split-VM injection at scale, and the capability claim.
  E03's VLAN lane is a hard dependency because preflight check 8 needs the
  network realization on both sides.

Nothing in E09-lab may be reported as production readiness; the evidence doc
records the lane explicitly.

## 10. Risks and rollback

- Risk: two hosts write the same disk. Mitigation: the destination gets only a
  **standby no-write** open before cutover; it activates `E+1` only after
  `send_migration` has definitively stopped the source. Preflight, attach, and
  resume all check the CP-committed lease. `direct=true` (O_DIRECT) keeps the
  two hosts' caches coherent.
- Risk: in-doubt cutover. Mitigation: `migration_intent` + durable phase + audit;
  operator inspection, never a blind retry, never a source resume.
- Risk: blackout SLO missed under load. Mitigation: measured histogram and an
  alert; it never aborts a cutover and the SLO is not claimed until the 3/5-node
  runs pass (D-CL8).

## 11. References

- `docs/specs/adr/033-live-migration-shared-storage.md`
- `docs/specs/adr/056-migration-memory-stream-tls.md` (native TLS memory stream, implemented fail-closed in #1246; unqualified)
- `docs/specs/adr/012-*` (pause-first fallback)
- `docs/specs/adr/029-multi-host-dispatch.md` (dispatch transport)
- `docs/specs/cluster/live-migration-cluster-spec.md`
- `docs/specs/component/live-migration-spec.md` (#394/#656 gate)
- `docs/specs/contracts/chv-live-migration-v1.md` (§3–§6)

**No capability claim.** Passing E09 proves shared-storage memory migration
only; local-storage live migration and post-copy remain unclaimed and must not
appear in UI or release notes. Native TLS for `tcp:` migration memory streams
(ADR-056) is implemented fail-closed in #1246 but remains unqualified until
nested-KVM packet-capture evidence is recorded and reviewed under
`docs/evidence/`; no document or UI may claim qualified encrypted migration
before then.
