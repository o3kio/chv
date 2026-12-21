# Phase 7 — Core-managed live migration/re-homing and first Phase-6/7 lab qualification

**Status:** execution plan (2026-12-20), recorded before implementation.
**Predecessors:** [`2026-12-20-phase-6-e08-recovery-row10-and-ui-qualification.md`](2026-12-20-phase-6-e08-recovery-row10-and-ui-qualification.md),
[`2026-12-20-phase-5-evidence-legacy-parity-and-cluster-execution-plan.md`](2026-12-20-phase-5-evidence-legacy-parity-and-cluster-execution-plan.md),
and the issue audit in [`2026-12-18-open-issues-audit-and-next-phase-plan.md`](2026-12-18-open-issues-audit-and-next-phase-plan.md).
**Baseline:** `origin/main` at `7ebe9777` (Phase 6 merges #1164 plan, #1165 UI
gallery, #1166 E08 offline migration), with **20 open issues** and no open pull
requests at planning time. Phase 6 row 10 is implemented on
`feat/p6-row10-core-native-copy` pending review/PR/merge; Phase 6's bounded
nested-lab run (P6-5) has not run yet.

This is a planning artifact. It does not change product/runtime code, the
`release/0.4` branch, tags, assets, release status or qualification claims.
Product work stays on `main`; only classified blocker/docs changes go to
`release/0.4` with an explicit `Window restart` decision. Lab evidence remains
lab-only nested-KVM evidence, not release, bare-metal or field qualification.

## 1. Current state and why this phase

### 1.1 Verified state at planning time

- **Phase 6 merged work:** E08 offline local→NFS volume migration port and #893
  recovery/portability fixes are on `main` (#1166), with unit/integration
  evidence and explicitly unrun runtime lanes in
  `docs/evidence/cluster-1.0/E08-volume-migration.md`. The UI qualification
  gallery is on `main` (#1165) as documentation only; #1117/#1123/#1133 remain
  open because manual keyboard/screen-reader and human usability evidence is
  still pending. #893 is closed; #870 remains open pending runtime lanes.
- **Phase 6 row 10:** Core-managed copy dispatch/replay/observation work is on
  `feat/p6-row10-core-native-copy` (review/PR/merge pending). #1050 remains
  **OPEN/NO-GO**; no legacy code has been deleted.
- **E09 shared-storage migration:** `crates/chv-controlplane-service/src/migration_shared.rs`
  implements the shared-storage memory-only state machine and preflight, and
  `docs/evidence/cluster-1.0/E09-live-migration.md` records a two-node
  nested-KVM lab lane that ran with **both agents in `authority_mode=legacy`**.
  The lane proves the shared phase machine, `handoff_prepared` → pause →
  `activate(E+1)`, standby destination, and no-source-resume rules, but claims
  no multi-host qualification or blackout SLO.
- **Core-managed migration gaps:** `chv-agent-core` explicitly returns
  `unimplemented` for `migrate_vm` and `cancel_migration` when Core authority
  is active; CellHV Core has no migration operation model/executor arms; the
  CP shared migration path still drives legacy agent desired-state and
  migration RPCs; CP-driven core-managed drain/re-homing does not exist.
  `migration.live` remains fenced on legacy, and the default core-managed mode
  cannot migrate.
- **E07/E08/E04 runtime evidence:** E07 is `[CODE-SUPPORTED, UNQUALIFIED]`;
  cross-host/different-mount-path, lease-acquire race/cross-host attach,
  nonzero-`fsid` identity, and 5-node lanes are unrun. E08's 3-node/5-node/KVM/
  NFS/process-kill lanes are unrun. E04's running-VM snapshot/restart/cross-node
  lane is unrun; E11 remains fenced.
- **Release:** `v0.4.0-rc.23` is the only Stage C candidate. Its clean-install
  window opened 2026-12-18 and cannot close before 2027-01-08 (preferred
  2027-01-17). Day 1 is recorded; rc.23 remains unqualified and stable
  `v0.4.0` remains untagged.
- **Nested-KVM test host:** three isolated lab nodes exist under
  `/tmp/opencode/lab` (`192.168.122.11/12/13`), all enrolled in
  `core-managed` mode; host rc.23 services remain separate and must not be
  modified. Lab preflight/backups from Phase 6 are recorded under
  `/tmp/opencode/lab/evidence/`.

### 1.2 Why this is the next phase

1. **#871 (E09, p1) and #1050 rows 5/6 are the largest remaining cluster-1.0
   blockers.** The shared-storage migration machinery exists but cannot run in
   the shipped default authority mode. Core-managed migration admission,
   execution, cancellation and re-homing/drain are required before the
   default mode can migrate and before E10/E14 dependencies can progress.
2. **The migration design is already contract-first.** ADR-033,
   `docs/specs/cluster/live-migration-cluster-spec.md`,
   `docs/specs/contracts/chv-live-migration-v1.md`, the E09 epic and the Row
   8/9 disposition matrix define the safety rules (standby no-write open,
   `handoff_prepared(E+1)`, durable `migration_intent`, no source resume after
   `send_migration`, typed refusals, unconditional network isolation). Phase 7
   implements those rules inside Core authority rather than inventing a new
   migration protocol.
3. **The first bounded test environment run should follow reviewed merges.**
   Phase 6's P6-5 and Phase 7's new migration/parity slices need exact reviewed
   artifacts on the nested-KVM host. Running them together lets one honest lab
   pass cover E08/E07/E04/row-10/E09-core with exact commit and artifact hashes,
   without conflating lab evidence with release qualification.
4. **Ruling-dependent work must not be guessed.** Rows 1/3/16 (non-local/
   qcow2/attached storage classes), rows 8/9 (remaining network/effector
   surfaces), broader row-4 restore cases and row-15 removal gate still need
   explicit maintainer dispositions. Phase 7 records decision gates and does
   not silently decide them.

## 2. Phase 7 slices

| Slice | Track | Issues | Deliverable | Primary area |
|---|---|---|---|---|
| P7-0 | Plan | — | This reviewed plan | `docs/plans/` |
| P7-1 | Carry-over | #1050 row 10, #480 | Finish row 10 review/PR/merge; complete Phase 6 evidence bookkeeping | `chv-controlplane-service`, docs |
| P7-2 | Design | #871, #1050 rows 5/6 | Core-managed migration/re-homing design addendum and contract/checklist alignment | `docs/specs/`, ADR |
| P7-3 | Core substrate | #871, #1050 row 5 | Core migration operation/executor/journal substrate with restart/cancel/fence tests | `cellhv-core-*`, additive migrations |
| P7-4 | Agent parity | #871, #1050 row 5 | Core-managed agent `migrate_vm`/`cancel_migration` path; legacy compatibility preserved; capability fail-closed | `chv-agent-core`, proto/BFF as needed |
| P7-5 | CP orchestration | #871, #1050 row 5 | CP shared-storage migration works end to end on core-managed nodes with tickets, standby, activation, reaper and placement | `chv-controlplane-service` |
| P7-6 | Re-homing | #1050 row 6 | CP-driven core-managed drain/re-home semantics with failure/rollback and operator surface | `chv-controlplane-service`, BFF/CLI/UI as needed |
| P7-7 | Lab | #480, #869, #870, #866, #871 | First bounded Phase-6/7 nested-KVM environment run on exact reviewed artifacts | `docs/evidence/cluster-1.0/` |
| P7-8 | Release ops | rc.23 Stage C | Continue day-2+ evidence; no code change | `docs/release/`, qualification evidence |
| P7-9 | UI evidence | #1117, #1123, #1133 | Manual/human evidence if genuinely available; otherwise explicit outstanding decision | `docs/evidence/webui-ux/` |
| P7-10 | Ruling-gated | #1050 rows 1/3/4/8/9/15, #1059, #974, #1028, #1112, #865, #872, #873, #875, #186 | Decision gates only unless a ruling and prerequisite environment exist | docs/checklists |

### 2.1 P7-1 — Finish Phase 6 row 10 and carry-over

**Required outcome**

- Finish the review loop for `feat/p6-row10-core-native-copy`, fix findings,
  rerun affected checks, run the full repository gates, make signed commits,
  open the PR with high-risk disclosure, obtain fresh green CI on the exact
  head, and merge through the documented `protect-main` cycle.
- Update `docs/specs/ops/legacy-authority-retirement.md` row 10 only from merged
  code/test evidence; keep #1050 OPEN/NO-GO and do not delete legacy code.
- Record Phase 6 P6-5 as not yet run in Phase 7 tracking; do not claim E08/E07/
  E04 runtime lanes until P7-7 executes them.

**Proof**

- PR merged with review evidence to `NO FINDINGS`, green CI, and restored
  `protect-main` protection.
- Row 10 checklist and #1050 comment updated with merged commit/PR and
  truthful non-claims.

### 2.2 P7-2 — Core-managed migration/re-homing design addendum

**Required outcome**

- Record the Core-authority integration design before code:
  - **Operation model:** decide and document whether shared-storage migration in
    `core-managed` is a Core-native operation family (new `OperationKind`/
    durable operations and executor hooks) or a CP-journaled shared carrier
    with Core authority fences, consistent with ADR-016/ADR-029/ADR-033 and the
    E08 shared-carrier precedent. The design must name the durable migration
    intent/journal, agent-side fencing, CP ownership of migration rows and
    handoff tickets, and exact phase/progress mapping.
  - **Destination standby and lease rules:** preserve contract §4 rules 5–7,
    `handoff_prepared(E+1)`, standby no-write open, no source resume after
    `send_migration`, and no second writer.
  - **Cancellation/restart/recovery:** define Core/CP behavior for CP restart,
    agent SIGKILL, cancellation before/after send, `NeedsAttention`, and the
    reaper's blocked resume state.
  - **Re-homing/drain:** define explicit operator/CP-driven evacuation semantics
    for core-managed nodes, including capacity/health refusal and bounded
    failure behavior (no automatic HA/failover claim).
  - **Migration network isolation:** keep `MIGRATION_NETWORK_UNISOLATED`
    unconditional; explain how the lab's WireGuard/operator tunnel satisfies it
    and why E09-qual still depends on E03 VLAN isolation.
- Update the contract/spec/ADR references and the #1050 checklist rows 5/6 only
  as design/disposition statements; no behavior is claimed by documentation.

**Proof**

- Reviewed docs PR; contract codes unchanged or additive with compatibility
  notes; `make docs-check`; no capability or qualification claim.

### 2.3 P7-3 — Core migration operation/executor substrate

**Required outcome**

- Add the approved Core migration operation kinds/commands and additive durable
  storage (immutable migration pin updated only via the normal migration
  process; never edit shipped migrations).
- Implement acceptance/idempotency/generation/placement fences, operation
  journal and status mapping, cancellation, restart recovery, and executor
  hooks that invoke the existing `send_migration`/`receive_migration`
  primitives rather than reimplementing Cloud Hypervisor migration.
- Persist source-side migration intent before any send; an unresolved intent
  must block start/restart/automatic recovery. After send is invoked, never
  auto-resume the source.
- Model standby destination create/no-write lease ticket checks and activation
  without weakening single-writer enforcement; fail closed on unknown/ambiguous
  state and map typed errors through `chv-errors`.

**Proof**

- Unit/integration tests for acceptance/replay, generation and placement fences,
  pre-send rollback, post-send `NeedsAttention`, cancel idempotency, restart
  recovery, unresolved-intent refusal, and no-source-resume across CP/agent
  restart.
- Additive migration uniqueness/immutability checks, workspace gates and
  high-risk data-path/lifecycle disclosure in the PR.

### 2.4 P7-4 — Core-managed agent migration/cancel parity

**Required outcome**

- Replace the core-managed `unimplemented` refusal in `migrate_vm` and
  `cancel_migration` with the approved Core-routed path, preserving the legacy
  `local_precopy`/`pause_first` behavior unchanged for explicit `legacy` nodes.
- Keep fail-closed capability/mixed-version behavior: a CP that requests
  shared-storage migration must not silently downgrade to pause-first or legacy
  replay when the agent does not support the Core path; unknown modes and
  authority mismatches refuse with typed errors.
- Enforce agent-side preflight/fencing (including O_DIRECT proof, migration
  intent, lease/standby rules, destination conflict, receiver URL validation)
  in addition to CP admission; no second writer and no source resume after
  send.
- Update the Row 8/9 executable disposition table and retirement checklist row 5
  truthfully; keep #1050 open.

**Proof**

- Unit/integration tests for core-managed source/destination success,
  preflight refusal codes, replay/cancel, restart/SIGKILL ambiguity, legacy
  regression, capability fail-closed, and authority mismatch.
- Proto changes only if required; never hand-edit `gen/rust`; run workspace
  build and proto lint/breaking checks where available.

### 2.5 P7-5 — CP core-managed shared-storage orchestration

**Required outcome**

- Adapt the CP shared-storage state machine (`migration_shared.rs`,
  `migration.rs`, `migration_reaper.rs`, orchestrator dispatch) to work with
  core-managed nodes end to end:
  - request/preflight/in-flight admission and idempotent replay;
  - `handoff_prepared(E+1)` commit, destination standby create, receiver ack
    validation, durable `send_invoked_at`, source dispatch, cutover and
    activation, lease promotion, placement commit;
  - cancellation, timeout, reaper behavior, orphaned handoff cleanup, and
    post-cutover recovery (`NeedsAttention`/blocked resume, never rollback);
  - truthful operation/API/CLI/UI status and refusal/error mapping;
  - no accepted-without-dispatch truth gap and no silent legacy lane entry.
- Preserve the legacy fenced path and `migration.live` gate behavior until its
  own retirement is approved; do not claim E09 qualification.

**Proof**

- Existing shared-migration tests updated/expanded to cover both legacy and
  core-managed authority where behavior differs, plus CP restart between
  critical steps, destination failure pre-cutover, source send failure/unknown,
  cancel, reaper stall, and placement conflict.
- High-risk disclosure and linked tests in the PR.

### 2.6 P7-6 — CP-driven core-managed drain and re-homing

**Required outcome**

- Implement CP-driven re-home/evacuation for core-managed nodes using the
  approved migration path, or record the minimal explicit operator procedure
  if a bounded implementation is not feasible in this phase; no automatic
  evacuation or HA/failover claim.
- Define and test:
  - `DrainNode`/`EnterMaintenance` behavior with running workloads on
    core-managed nodes (block/refuse or bounded evacuation plan only when
    explicitly requested and preflight-clean);
  - migration preconditions/refusals per VM, partial failure, rollback before
    send, `NeedsAttention` after send, retry/operator inspect rules;
  - placement/membership/health interaction and truthful status/audit output.
- Update retirement checklist row 6 only with linked code/evidence.

**Proof**

- Tests for drain admission, evacuation success/refusal/partial failure,
  cancellation, and restart/reaper convergence; docs/runbook updates; no
  claim of HA or automatic self-healing.

### 2.7 P7-7 — First bounded Phase-6/7 nested-lab test environment run

**Prerequisites:** implementation PR heads/slices independently reviewed to
`NO FINDINGS`, fresh green CI on exact heads, merged as applicable; Phase 6
preflight/backups verified; host rc.23 services untouched; lab nodes isolated
under `/tmp/opencode/lab`.

**Required outcome**

- Build an exact-commit release artifact from the reviewed merged tree using
  the Node 22 toolchain; record commit, binary and tarball hashes.
- Install **only** on lab nodes `ubuntu@192.168.122.11/12/13`; preserve per-node
  backups (SSH/config/PKI/enrollment); verify host service identity/PIDs and
  `/dev/kvm` before/after; clean leaked lab residuals.
- Configure lab-only NFS/mounts/exports, canonical export registration
  (`192.168.123.13`/`/srv/chv-export`), and the operator/WireGuard migration
  tunnel needed for shared migration; verify `node_nfs_mounts` advertises
  `nfs` and the CP migration config/network CIDR is valid.
- Run bounded lanes and record exact commands/results:
  - **E08:** offline local→NFS copy/verify/commit, start on node3, rollback;
    bounded restart/kill-mid-copy recovery if feasible.
  - **E07:** portable export identity/lease checks available on the 3-node lab.
  - **E04:** running-VM snapshot/restart/cross-node lane if capacity and
    prerequisites permit; otherwise record deferred with the exact reason.
  - **Row 10:** core-managed snapshot/clone operations without the legacy copy
    lane, replay/restart behavior.
  - **E09:** core-managed shared-storage migration bounded lane on the nested
    lab; record pass/fail/refusals, guest continuity, placement/lease result,
    and unrun rows. Do not claim 3/5-node 100-migration runs, blackout SLO,
    split-VM/scale qualification, HA or production readiness.
  - **#480:** bounded lifecycle regression smoke.
- Write `docs/evidence/cluster-1.0/2026-12-20-phase-7-first-environment.md` (or
  dated final run record) with exact commit/artifact hashes, raw artifact
  manifest under `/tmp/opencode/lab/evidence/...`, pass/fail/gap table and
  non-claims; update #480/#869/#870/#866/#871/#1050 comments only with actual
  results.

### 2.8 P7-8 — Release operations (Stage C, no code)

- Continue rc.23 Stage C day-2+ evidence recording with real observations only;
  no backfill.
- Do not cut/tag stable, move rc.23 tags/assets, or change `release/0.4`
  without a classified blocker/docs decision and explicit `Window restart`.
- Phase 7 product work is post-rc.23 and is not v0.4.0 qualification evidence.

### 2.9 P7-9 — UI manual/human evidence (#1117, #1123, #1133)

- Manual keyboard/screen-reader/reflow verification and human usability
  sessions remain pending. Do not fabricate findings, timings or participant
  evidence.
- If real evidence is available, run/record it and fix defects found; otherwise
  record an explicit maintainer decision that the evidence remains outstanding
  and keep issue statuses truthful.

### 2.10 P7-10 — Ruling-gated and post-stable items

No implementation without recorded maintainer rulings and required
environments:

- **#1050 rows 1/3/16:** backend-qualified Core non-local (`lvm`/`ceph`/
  `iscsi`/`nfs`), qcow2/unknown and attached create/restore/resize vs explicit
  unsupported disposition/removal.
- **#1050 rows 8/9:** remaining network/effector surfaces — implement Core
  operation model or explicitly disposition/retire; preserve
  `apply_network_policy` carve-out.
- **#1050 row 4:** broader snapshot-restore cases beyond narrow stopped-VM
  artifacts; keep narrow scope truthful.
- **#1050 row 15:** deprecation/removal release gate after stable; no deletion
  without all seven mode-matrix exit criteria and reviewed evidence.
- **#974** (boot-volume reclamation policy), **#1024** (`serde-saphyr` 3.x),
  **#1028** (dedicated `chv-stord` user; named hardware validator), **#1059**
  (bare-metal/reboot/power-cut; maintainer gate ruling), **#1112** (E14
  active-passive CP replication: gated on E09 M4 + E11 key separation),
  **#865** (E03 VLAN environment), **#872** (E10 after E09/E07), **#873**
  (E11 fenced), **#875** (E13 terminal qualification), **#186** (VMware
  backlog), **#1051** (opportunistic non-conflicting module splits only).

## 3. Open-issue disposition at Phase 7 baseline

Statuses verified against live GitHub issue state and `origin/main` `7ebe9777`.

| Issue | Priority/labels | Phase 7 disposition |
|---|---|---|
| #1050 | p1, pre-production | **Top track; stays OPEN/NO-GO.** Carry row 10 (P7-1), implement rows 5/6 (P7-2–P7-6), update checklist rows only with evidence; no legacy deletion or #1050 closure. |
| #871 | p1, pre-production | Implement Core-managed shared-storage migration path (P7-2–P7-5), then bounded nested-lab core-managed lane (P7-7). Keep E09-qual 3/5-node/100-run/blackout SLO unrun unless actually executed; no qualification claim. |
| #869 | p1, pre-production | Keep open; P7-7 records E07 portable/lease lab results. 5-node/nonzero-fsid/lease-race/cross-host runtime lanes remain open unless run. |
| #870 | p2, pre-production | Keep open pending P7-7 bounded E08 runtime lane; E08 code is merged on `main`. |
| #866 | p2, pre-production | Keep open pending P7-7 running-VM/restart/cross-node lane; E11 remains gated. |
| #480 | p2, testing | Keep umbrella open; P7-1/P7-7 record bounded lane results and gaps; formal failure/scale matrix stays E13. |
| #1117 | enhancement | Keep open; P7-9 manual/human evidence pending. |
| #1123 | p1, enhancement | Keep open; manual keyboard/screen-reader/reflow evidence pending (P7-9). |
| #1133 | p2, testing | Keep open; human study pending (P7-9). |
| #1112 | p2, security, data-protection | Gated design-only E14; do not implement before E09 M4 + E11 key separation; record gate review only (P7-10). |
| #865 | p2, pre-production | Environment-deferred E03; no half-built VLAN implementation (P7-10). |
| #872 | p2, pre-production | Blocked E10; no implementation until E09/E07 lanes accepted (P7-10). |
| #873 | p2, pre-production | E11 stays fenced; no un-fencing; prerequisite key-separation/contract work only if gated criteria clear (P7-10). |
| #875 | p2, pre-production | E13 terminal qualification not started; metadata/gating only; no claim (P7-10). |
| #974 | bug, p2, data-protection | Conditional post-stable; no blind row delete; product decision required (P7-10). |
| #1024 | p2, dependencies | Conditional post-stable parser migration; not release-blocking (P7-10). |
| #1028 | p2, security, pre-production | Conditional post-stable after stable + named validator; no bundling (P7-10). |
| #1059 | p2, testing, pre-production | Maintainer ruling required; no fabricated bare-metal/power-cut evidence (P7-10). |
| #1051 | p2, refactor | Opportunistic conflict-free module splits only; not a Phase 7 blocker (P7-10). |
| #186 | enhancement | Backlog awaiting product rulings/fixture (P7-10). |

## 4. Execution and review workflow

For each implementation slice:

1. Use one isolated worktree/branch from `origin/main`; implement in that
   worktree, with subagents only within the bounded slice scope.
2. Run targeted checks first, then the repository gates required by the
   touched area (workspace nextest/clippy/doctest/build, UI check/test/build,
   migration checks, docs-check, `git diff --check`, proto regeneration/build
   when touched).
3. Run independent review-loop subagents on the branch; fix every substantive
   finding, rerun affected checks, and repeat until `NO FINDINGS`.
4. Require fresh green CI on the exact PR head before merge; rebase and
   revalidate reviewed slices sequentially when resolving conflicts. Any
   same-account direct merge must follow the documented `protect-main`
   backup/disable/expected-SHA/merge/restore/verify cycle and verify protection
   is restored.
5. Push the reviewed branch and open a PR with summary, tests, linked issues and
   high-risk disclosure where applicable. Do not merge without the documented
   review/CI process.
6. Record evidence only after it is actually produced from the exact reviewed
   commit; never claim a lane, qualification or manual result that did not run.

Slices P7-3 → P7-4/P7-5 → P7-6 are dependency-ordered; design (P7-2) must merge
before substrate/implementation. P7-1 and P7-8/P7-9 tracks can proceed in
parallel without overlapping files. P7-7 lab work is serialized against lab
nodes and runs only after the exact reviewed artifacts are ready.

## 5. Validation commands

```bash
# Rust/BFF/control-plane slices (targeted first)
cargo check -p <package>
cargo test -p <package>
cargo clippy -p <package> --all-targets -- -D warnings
# Proto changes: never hand-edit gen/rust; run workspace build
cargo build --workspace
(cd proto && buf lint)
(cd proto && buf breaking --against '../.git#ref=refs/remotes/origin/main,subdir=proto')

# Migration changes (additive only; never edit shipped migrations)
./scripts/check-migrations-unique.sh
CHV_MIGRATION_BASE_REF=origin/main python3 -B -m unittest tests/test_migrations_immutable.py

# UI slices (Node 22.24 via /tmp/opencode/node22)
export PATH=/tmp/opencode/node22/bin:$PATH
npm --prefix ui run check
npm --prefix ui test
npm --prefix ui run build

# Repository gates before opening a PR
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo build --workspace
git diff --check
make docs-check
```

High-risk changes (data-loss/data-protection, lifecycle/authority, migrations,
storage migration, credential/trust) require `CONTRIBUTING.md` disclosure and
linked verification evidence.

## 6. Decisions and constraints

- **Maintainer rulings still needed** for rows 1/3/16 storage-class scope,
  rows 8/9 per-surface dispositions, broader row 4 restore cases, row 15
  removal gate, #974 policy, #1059 bare-metal gate status, #1028 validator,
  E14 start gate, E03 VLAN environment and #186. Phase 7 does not silently
  decide these.
- **No fabricated human/UI evidence:** #1123/#1133 manual keyboard/screen
  reader and human usability remain pending unless actually run by people.
- **No premature legacy deletion:** Phase 7 migration/re-homing work must
  preserve explicit legacy compatibility where required and keep #1050
  OPEN/NO-GO until all seven exit criteria pass.
- **No capability claims from unit/hermetic/legacy lab evidence:** E04
  running-VM snapshot/restart/cross-node remains unqualified unless its lane
  actually runs; E07 stays interim/unqualified; E08 is offline only; E09 core
  migration is not E09-qual; E11/E13/E14 remain unqualified; legacy
  `migration.live` stays fenced; E14 remains gated on E09 M4 + E11 key
  separation.
- **No release branch/tag mutation:** stable `v0.4.0` remains untagged until
  Stage C and all promotion gates complete.
- **Lab hygiene:** work stays under `/tmp/opencode/lab` and isolated
  worktrees; use only the lab key/known_hosts; preserve lab SSH/configs/PKI
  with per-node backups; record existing lab residuals and free-space/health
  conditions; do not replace/modify host rc.23 services, configs or packages;
  preserve host service identity and record before/after comparisons.
- **Migration network isolation:** shared-storage migration requires an
  exclusive migration VLAN or dedicated operator tunnel; no insecure toggle;
  the nested-lab WireGuard/operator tunnel is lab evidence only until E03
  qualification exists.

## 7. Completion criteria

- P7-0 plan merged as a reviewed docs PR.
- P7-1 row 10 merged after independent review to `NO FINDINGS`, fresh green CI
  and `protect-main` restore; row 10 checklist updated truthfully; #1050 stays
  open.
- P7-2 Core migration/re-homing design addendum reviewed and merged with no
  capability claim.
- P7-3/P7-4/P7-5 Core-managed migration implementation merged with unit/
  integration tests, independent review clean, high-risk disclosure and CI
  green; core-managed `migrate_vm`/`cancel_migration` no longer return
  `unimplemented` on the approved path; no source resume after send; no
  silent legacy downgrade.
- P7-6 re-homing/drain disposition implemented or explicitly documented with
  tested failure/refusal semantics and truthful row-6 update.
- P7-7 first Phase-6/7 bounded nested-lab environment run executed on exact
  reviewed/merged artifacts with evidence, artifact hashes and honest
  pass/fail/gap table; issues updated only with actual results; no false
  qualification.
- P7-8 Stage C continues with real day-2+ observations only; no rc.23 tag/asset/
  status mutation, no stable tag.
- P7-9 manual/human evidence either genuinely recorded or explicitly remains
  outstanding; no fabricated UI evidence.
- No unapproved ruling-dependent implementation, no legacy deletion, no
  unqualified multi-host/HA/scale/E09-qual claim, and no premature legacy
  removal claim.
