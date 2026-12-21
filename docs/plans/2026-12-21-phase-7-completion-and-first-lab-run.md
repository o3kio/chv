# Phase 7 completion and first bounded nested-lab run

**Status:** execution plan (2026-12-21), recorded before P7-4/P7-5/P7-6/P7-7
implementation.

**Baseline:** `origin/main` at `baa130d087f78a347cfe78d854302cb65ac442c9`
(P7-3 merged via PR #1170), with the P7-2 design addendum and P7-1 row 10
already merged.

**Predecessor plan:**
[`2026-12-20-phase-7-core-live-migration-and-lab-qualification.md`](2026-12-20-phase-7-core-live-migration-and-lab-qualification.md).

**Design authority:**
[`core-managed-live-migration-design.md`](../specs/cluster/core-managed-live-migration-design.md),
[`live-migration-cluster-spec.md`](../specs/cluster/live-migration-cluster-spec.md),
[`chv-live-migration-v1`](../specs/contracts/chv-live-migration-v1.md), and
ADR-016/029/030/033/050. Those documents remain authoritative; this plan
records the bounded execution order, subagent scope, review loop, and lab
prerequisites for the remaining Phase 7 slices.

This is a planning artifact only. It changes no product/runtime code, release
branch, tag, asset, qualification claim, or legacy disposition. Product work
stays on `main`; `v0.4.0-rc.23` remains the published unqualified candidate
with its Stage C window time-gated. No stable tag is authorized by this work.

## 1. Scope and non-claims

Complete the remaining Phase 7 implementation slices and then run the first
bounded nested-KVM lab environment pass on the current host:

| Slice | Scope | Issues |
|---|---|---|
| P7-4 | Core-managed agent `migrate_vm`/`cancel_migration` parity, capability fail-closed, preflight/fencing/replay/cancel/restart tests, legacy preservation | #871, #1050 row 5 |
| P7-5 | CP core-managed shared-storage orchestration, tickets/standby/activation/reaper/placement, additive schema as required | #871, #1050 row 5 |
| P7-6 | CP-driven core-managed drain/re-home plan with bounded semantics, refusals, audit/status, additive schema as required | #1050 row 6 |
| P7-7 | First bounded Phase-6/7 nested-lab run on exact merged artifacts using the current host as the testing instance | #480, #869, #870, #866, #871 |

Explicit non-claims and guards:

- **#1050 must be OPEN/NO-GO** for this entire work. It was prematurely closed
  on 2026-12-21; reopen it and restore the truthful tracking state. No legacy
  deletion and no authority-mode collapse is allowed. Rows 5 and 6 are updated
  only with linked code/test evidence.
- **No E09 qualification claim:** 3/5-node runs, 100 consecutive migrations,
  blackout SLO, split-VM scale injection, capability negotiation at scale,
  and HA/auto-failover remain unclaimed unless actually executed.
- **No capability overclaim:** unit/integration/hermetic tests and bounded lab
  lanes do not promote support tiers. `nfs`, multi-host, migration, snapshots,
  E11, E14, and scale remain at their truthful tiers.
- **No fabricated human evidence:** #1123/#1133 manual keyboard/screen-reader
  and human usability evidence remains genuinely pending.
- **No release mutation:** do not move rc.23 tags/assets, change
  `release/0.4`, cut rc.24, or tag stable `v0.4.0`. Continue Stage C evidence
  only from real observations on the preserved host.
- **No legacy downgrade:** core-managed requests must not silently fall back to
  legacy `local_precopy`/pause-first or legacy replay.
- **No host replacement:** the current host's rc.23 services, configs,
  packages, and data must remain untouched. Lab work uses only the isolated
  lab nodes under `/tmp/opencode/lab`.
- **No WireGuard/E03 qualification claim:** the operator WireGuard migration
  tunnel is lab-only configuration. It is not E03 VLAN qualification, it does
  not encrypt the Cloud Hypervisor migration stream, and E09 qualification
  still depends on E03/#865 and an independent transport-isolation proof.

## 2. Slice execution scopes

Every implementation slice runs in a fresh isolated worktree and branch from
the then-current `origin/main`, implemented by a bounded subagent that does
not push. Each slice is independently reviewed to `NO FINDINGS`, fixed, and
revalidated before any push or PR.

### 2.1 P7-4 — Core-managed agent migration/cancel parity

**Branch/worktree:** `feat/p7-4-core-agent-migration-parity` in an isolated
worktree from `origin/main` `baa130d0` (reuse `/root/p7-agent-parity` only
after confirming it is clean at `baa130d0`).

**Affected packages/files:**
- `crates/chv-agent-core/src/agent_server.rs` — replace exact core-managed
  `unimplemented` refusals for `migrate_vm`/`cancel_migration` with the
  Core-routed path; keep explicit `legacy` behavior unchanged.
- `crates/chv-agent-core/src/migration.rs` — adapt shared send/receive/cancel
  bridge to the P7-3 Core operation/record/fence substrate without duplicating
  Cloud Hypervisor migration.
- `crates/chv-agent-core/src/reconcile.rs`, `cache.rs`,
  `core_migration_fence_oracle.rs`, `lease_fence_oracle.rs`,
  `daemon_clients.rs`, `resources.rs` as required — read-only Core
  migration/prepared-hint fence projections; no legacy NodeCache authority.
- `crates/chv-agent-runtime-ch/src/core_runtime.rs` and related runtime hooks
  only if required — standby/activation/preflight behavior.
- `docs/specs/ops/legacy-authority-retirement.md` and row 8/9 executable
  disposition notes — update retirement row 5 and the `migrate_vm`/
  `cancel_migration` Row 8/9 table notes truthfully with linked tests; keep
  rows 8/9 open pending the remaining effector dispositions.
- Additive proto only if strictly required; never hand-edit `gen/rust`.

**Required behavior/tests:**
- Core-managed source/destination shared-storage migration through the approved
  P7-3 operations using existing CH primitives;
- preflight refusal codes (O_DIRECT, receiver URL/network isolation,
  destination conflict, unhealthy/not-running, fresh local state), standby
  no-write/boot refusal, activation promotion;
- replay/conflict/cancel pre- and post-send, receiver-ready boundary, source
  and destination restart/SIGKILL ambiguity, unresolved source intent blocking
  start/recovery;
- legacy explicit-mode regression;
- capability missing/unknown-mode/authority-mismatch refusal with no silent
  legacy downgrade and no source resume after send.

**Validation:** targeted `cargo check/test/clippy` for affected crates, then
workspace build, nextest, doctests, clippy, fmt, migration checks if touched,
`make docs-check`, `git diff --check`.

### 2.2 P7-5 — CP core-managed shared-storage orchestration

**Branch/worktree:** `feat/p7-5-cp-core-migration-orchestration` from the
`origin/main` that includes merged P7-4.

**Affected packages/files:**
- `crates/chv-controlplane-service/src/migration_shared.rs` — add the
  core-managed orchestration branch that submits/observes Core operations and
  preserves the legacy branch.
- `crates/chv-controlplane-service/src/migration.rs`,
  `migration_reaper.rs`, `orchestrator.rs` — Core lane selection,
  observation/forward recovery, preflight, ticket/standby/receiver boundary,
  send marker, cutover, activation, lease promotion, placement commit,
  cancellation, stall/orphan cleanup.
- `crates/chv-controlplane-store` and one additive CP migration only if
  required — Core operation links/lane/authority markers; never edit shipped
  migrations; keep the immutable pin correct.
- Reuse existing migration routes, request types, and BFF/CLI/status surfaces
  with approved additive status/refusal fields only as needed; invent no new
  public migrate route.

**Required behavior/tests:**
- Both legacy and core-managed authority covered where behavior differs;
- preflight refusal journals nothing; idempotent replay;
- CP restart between `Prepared`/`Transferring`/post-send/`Activating`/placement
  commit;
- destination failure pre-cutover, source send failure/unknown, cancel
  before/after send, receiver-ready pre-send boundary;
- reaper stall/blocked resume, orphaned ticket/standby cleanup, placement
  conflict/stale generation;
- no accepted-without-dispatch truth gap and no silent legacy lane entry;
- existing legacy migration tests remain green.

**Validation:** targeted CP/store tests first, then full repository gates,
migration uniqueness/immutability, proto regeneration/`buf` when touched, and
high-risk PR disclosure with linked tests.

### 2.3 P7-6 — CP-driven core-managed drain and re-homing

**Branch/worktree:** `feat/p7-6-cp-core-drain-rehome` from the `origin/main`
that includes merged P7-5.

**Affected packages/files:**
- `crates/chv-controlplane-service/src/lifecycle.rs` — `drain_node` and
  `enter_maintenance` core-managed semantics for running workloads. Only an
  explicit operator `DrainNode` request starts a re-home plan;
  `enter_maintenance` never starts migration or auto-evacuation. Include
  force/reason audit and active-migration/re-home refusal or explicit
  disclosure.
- New bounded re-home module in `chv-controlplane-service` (or bounded
  additions in lifecycle/orchestrator) — durable, level-triggered plan with
  per-VM preflight/destination/refusal state.
- `crates/chv-controlplane-store` and one additive CP migration only if
  required — durable plan/entry table; additive only.
- BFF/CLI/UI only if needed for truthful per-VM plan/refusal status; docs and
  runbook updates; existing canonical metrics/audit pattern only.

**Required behavior/tests:**
- drain admission with no workloads; migratable plan success; non-migratable
  or preflight-refused VM blocks with typed reason and stays running;
- capacity/health/placement refusal; explicit operator target handling;
- evacuation success, partial failure (completed, pre-send rolled back,
  post-send `NeedsAttention`), cancellation before/after send; a post-send
  `NeedsAttention` stops scheduling new VMs on that node until explicit
  operator action after inspection;
- explicit operator cancel stops scheduling further evacuations (pre-send
  attempts cancel safely; post-send attempts stay `NeedsAttention`); blocked
  drain never auto-cancels to `Cordoned`;
- CP restart/reaper convergence; no auto-evacuation on node health failure or
  unreachable node;
- `allow_workload_stop` explicit stop semantics without silent conversion;
- `EnterMaintenance` refusal/force+reason semantics: force performs no
  migration or stop and must not hide or cancel a non-terminal migration or
  re-home plan; audit/observability output;
- no HA/auto-failover claim; row 6 updated only after linked evidence.

**Validation:** targeted CP/store/BFF/CLI tests, full repository gates,
migration checks if touched, UI checks if touched, high-risk disclosure.

## 3. Review, CI, and merge loop

For each implementation branch:

1. **Subagent implementation** in the isolated worktree, no push; inspect
   commit(s), signature, diff, and scope before review.
2. **Independent review subagent(s)** on the branch with the authoritative
   specs, safety invariants, tests, and non-claims in scope. Loop: fix every
   substantive finding, rerun affected checks, and repeat until
   `NO FINDINGS`.
3. **Repository gates** on the final reviewed head:
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo nextest run --workspace --no-fail-fast`
   - `cargo test --workspace --doc`
   - `cargo build --workspace`
   - migration uniqueness/immutability when migrations are touched
   - Node 22 UI gates when `ui/` is touched
   - `make docs-check`, `git diff --check`
   - proto regeneration/buf checks where available; CI covers `buf` lint and
     breaking checks.
4. **Push and open PR** with truthful summary, scope, tests, linked issues,
   non-claims, and high-risk disclosure per `CONTRIBUTING.md`.
5. **Exact-head CI green** including `buf`; then merge using the documented
   same-account `protect-main` backup/disable/expected-SHA/merge/restore/verify
   cycle. Never leave protection disabled.
6. **Issue updates** only with merged commits, actual evidence, and explicit
   gaps/non-claims. Reopen/keep #1050 OPEN/NO-GO; keep #871/#869/#870/#866/#480
   open unless acceptance is actually met.

## 4. P7-7 — first bounded nested-lab run

Run only after P7-4/P7-5/P7-6 are merged and any required reviewed fixes are
on `main` (or on exact reviewed/merged artifacts, with hashes recorded).

**Host/lab rules:**
- Use the current host as the nested-virtualization testing instance.
- Preserve host rc.23 services, configs, packages, and data. Record host
  service identity/PIDs and `/dev/kvm` before and after; never modify host
  rc.23 services/configs/packages.
- Use only `/tmp/opencode/lab`, `/tmp/opencode/lab/id_lab`,
  `/tmp/opencode/lab/known_hosts`, and lab nodes `ubuntu@192.168.122.11`,
  `192.168.122.12`, `192.168.122.13`.
- Back up per-node lab SSH/config/PKI/enrollment before changes; record
  free-space/health/residuals; clean only provably lab-owned residuals.

**Artifact and configuration:**
- Build the exact-commit release artifact with Node 22 (`/tmp/opencode/node22`)
  and record commit, binary hashes, tarball hashes, and build logs.
- Install only on the isolated lab nodes.
- Configure lab-only canonical NFS export `192.168.123.13:/srv/chv-export`,
  node mounts, migration signing secret, and the operator/WireGuard migration
  tunnel/network CIDR. Verify `node_nfs_mounts` advertises `nfs` and the CP
  migration config/network CIDR is valid. The WireGuard tunnel is lab-only
  configuration; it is not E03 VLAN qualification, does not encrypt the
  migration stream, and does not remove the E03/#865 dependency for E09
  qualification.
- Keep all lab evidence under `/tmp/opencode/lab/evidence/...` and write a
  dated record under `docs/evidence/cluster-1.0/`.

**Bounded lanes (record actual pass/fail/refusal/gap for each):**
- **E08:** offline local→NFS copy/verify/commit, start on destination node,
  rollback; bounded restart/kill-mid-copy recovery where feasible.
- **E07:** portable export identity/lease checks available on the 3-node lab.
- **E04:** running-VM snapshot/restart/cross-node lane if capacity and
  prerequisites permit; otherwise record deferred with exact reason.
- **Row 10:** core-managed snapshot/clone operations and replay/restart
  behavior without legacy copy lane.
- **E09:** bounded core-managed shared-storage migration on the nested lab,
  recording pass/fail/refusals, guest continuity, placement/lease result, and
  unrun rows.
- **#480:** bounded lifecycle regression smoke.

The evidence record must include exact commit/artifact hashes, commands,
topology, pass/fail/gap table, artifacts, and explicit non-claims, including
that the operator WireGuard tunnel is lab-only, is not E03 VLAN qualification,
does not encrypt the migration stream, and that E09 qualification still
depends on E03/#865 and independent transport-isolation proof. Update
#480/#869/#870/#866/#871/#1050 comments only with actual results; no
qualification claim from lab evidence and no issue closure by prose.

## 5. Completion criteria for this phase

- P7-4/P7-5/P7-6 implementation merged after independent review to
  `NO FINDINGS`, signed commits, full gates, high-risk disclosure, exact-head
  CI green including `buf`, and verified `protect-main` restore.
- Core-managed `migrate_vm`/`cancel_migration` no longer return `unimplemented`
  on the approved path; legacy explicit compatibility is preserved; no source
  resume after send; no silent legacy downgrade.
- CP core-managed migration works through the approved operation/lease/standby/
  activation/reaper/placement semantics with restart/cancel/unknown coverage.
- CP-driven core-managed drain/re-home has tested bounded success/refusal/
  partial-failure/cancel/restart semantics and truthful row-6 documentation.
- #1050 is OPEN/NO-GO; no legacy deletion; no unapproved ruling-dependent
  implementation; no release/tag mutation or fabricated human/manual evidence.
- First bounded nested-lab run is executed on exact merged artifacts with
  preserved host rc.23 services, recorded hashes/commands/results/gaps, and
  truthful issue/evidence updates.
