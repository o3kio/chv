# Phase 6 — E08 recovery, Core-native copy parity, UI qualification evidence, and first nested-lab environment tests

**Status:** execution plan (2026-12-20), recorded before implementation.
**Predecessors:** [`2026-12-20-phase-5-evidence-legacy-parity-and-cluster-execution-plan.md`](2026-12-20-phase-5-evidence-legacy-parity-and-cluster-execution-plan.md),
[`2026-12-19-phase-4-ux-operational-and-lab-execution-plan.md`](2026-12-19-phase-4-ux-operational-and-lab-execution-plan.md),
and the issue audit in [`2026-12-18-open-issues-audit-and-next-phase-plan.md`](2026-12-18-open-issues-audit-and-next-phase-plan.md).
**Baseline:** `origin/main` at `21905dc7` (Phase 5 Wave-1 merges P5-L1 #1163,
P5-C3 #1162, P5-C1 #1161, P5-L4 #1160 and the Phase 5 plan #1159), with
**21 open issues and no open pull requests** at planning time.

This is a planning artifact. It does not change product/runtime code, the
`release/0.4` branch, tags, assets, release status or qualification claims.
Product work stays on `main`; only classified blocker/docs changes go to
`release/0.4` with an explicit `Window restart` decision. Lab evidence remains
lab-only nested-KVM evidence, not release, bare-metal or field qualification.

## 1. Current state and why this phase

Phase 5 Wave 1 landed the bounded safety/parity/evidence slices on `main`:

- P5-L1 fixed accepted node-control operations that previously could not
  dispatch (`PauseNodeScheduling`, `ResumeNodeScheduling`, `DrainNode`,
  `EnterMaintenance`, `ExitMaintenance`).
- P5-L4 exposed read-only VM `desired_generation` through BFF/proto/CLI/UI and
  fenced the snapshot-restore UI on missing/zero/invalid/stale generation.
- P5-C1 added hermetic E07 portable export-identity and lease-expiry evidence;
  cross-host/different-mount-path and 5-node runtime lanes remain unrun.
- P5-C3 hardened the core-managed running-VM snapshot lifecycle and tests;
  the running-VM/restart/cross-node lab lane remains to be run.

The highest-value remaining work is now concrete:

1. **E08 (#893/#870) is the nearest storage-path delivery.** The offline
   local→NFS copy/verify/commit substrate exists on unmerged
   `origin/feat/e08-volume-migration` (`c53d4a02`), but it is not ported to
   current `main`, still uses a migration number predating current main, and
   has three unresolved recovery/portability blockers.
2. **#1050 row 10 is the next self-contained legacy-parity slice.** Core-managed
   copy operations still depend on the supervised legacy copy lane
   (`legacy_copy_replay_v1`, `SupervisedLegacyCopy`,
   `[orchestrator.legacy_copy]`, replay fence and metrics). Moving copy
   dispatch/replay/observation to Core-native projection/status removes a
   named retirement blocker without deleting legacy code prematurely.
3. **UI UX implementation is complete but the documentation lacks a curated,
   truthful qualification view.** The 42 UX16 screenshots and automated journeys
   exist; #1123/#1133 manual/human evidence is still pending. A documentation
   gallery can present the improved UI with explicit fixture/mock caveats and
   reproducible capture commands, without claiming human usability or WCAG
   conformance.
4. **The nested-KVM test host is available.** Three isolated lab nodes already
   exist under `/tmp/opencode/lab` (`192.168.122.11/12/13`), with the host
   rc.23 services kept separate. After the implementation PRs are reviewed and
   opened, a bounded first Phase-6 lab run can exercise the implemented slices
   and record exact pass/fail/gaps.
5. **Release remains time-gated, not code-blocked.** `v0.4.0-rc.23` is the
   only Stage C candidate and remains unqualified; its window opened
   2026-12-18 and cannot close before 2027-01-08. Phase 6 changes do not enter
   rc.23 and do not invalidate its window.

## 2. Phase 6 slices

| Slice | Track | Issues | Deliverable | Primary area |
|---|---|---|---|---|
| P6-0 | Plan | — | This reviewed plan | `docs/plans/` |
| P6-1 | Storage | #893, #870 | Port E08 to current `main`, close recovery/portability blockers, tests/evidence wording | `chv-controlplane*`, `chv-agent-core`, `chv-stord*`, BFF/CLI, migrations, proto |
| P6-2 | Legacy parity | #1050 (row 10) | Core-native copy dispatch/replay/observation; remove/fence legacy copy lane after compatibility | `chv-agent-core`, `chv-controlplane-service`, config/metrics, docs |
| P6-3 | UI evidence | #1117, #1133, #1123 | Curated UI qualification gallery/screenshots for documentation with reproducible capture and caveats | `docs/evidence/webui-ux/`, docs navigation |
| P6-4 | Release ops | rc.23 Stage C | Continue day-2+ operations; no code change | `docs/release/`/qualification evidence |
| P6-5 | Lab | #480, #869, #866, #893, #870 | First bounded Phase-6 nested-lab test-environment run after implementation; record exact results | `docs/evidence/cluster-1.0/` |

### 2.1 P6-1 — E08 offline volume migration port and #893 recovery (#893, #870)

**Required outcome**

- Rebase/port `origin/feat/e08-volume-migration` onto current `origin/main`
  without losing its copy/verify/commit/rollback behavior. The branch's
  `0089_volume_migrations.sql` collides with main's
  `0089_network_vlan_fields.sql` (main ends at `0102` at baseline); renumber
  the additive CP migration to the next free version, pin the new migration
  in `tests/fixtures/immutable-migrations.sha256`, and never edit a shipped
  migration.
- Close the three #893 blockers with tests:
  1. **Portable locator / placement:** integrate the merged #1099 portable
     export registry/resolver (`export_ref`) so a committed volume is not
     pinned to the source node and can start on another node holding the same
     canonical export. Do not invent dataset/fsid lineage; preserve
     fail-closed unknown/disabled/stale/mismatched-export behavior.
  2. **Committed-final recovery:** after a stord or CP restart between the
     atomic rename and terminal commit, recover or guard the committed final
     artifact through a journaled digest/identity check (or guarded final
     discard for pre-swap rows); retries must not hit `RENAME_NOREPLACE`
     forever and must not silently discard a verified committed copy.
  3. **Accept-crash lease re-acquisition:** if `accept` commits a
     `volume_migrations` row and crashes before acquiring/recording the
     destination lease/epoch, `start`/`advance` must re-acquire or converge
     deterministically, without allowing a second live copy or bypassing the
     single-writer lease.
- Address the lower-priority review items where bounded: avoid exposing
  absolute host export paths to volume owners, prefer typed error mapping,
  make CLI `--wait` poll by operation id, and enforce the accept-time
  `StartVm` guard as early as the contract requires.
- Keep offline semantics explicit: stopped source, source retained until
  commit/rollback, no online/zero-downtime claim, no E11 backup/cross-cluster
  claim, no 5-node capacity claim unless actually run.

**Proof**

- Targeted Rust tests for copy/verify/commit/rollback, checksum mismatch,
  orphan cleanup, kill-mid-copy, stord/CP restart recovery, accept-crash lease
  re-acquisition, portable placement and typed refusals.
- Full workspace gates including `./scripts/check-migrations-unique.sh`,
  `CHV_MIGRATION_BASE_REF=origin/main python3 -B -m unittest
  tests/test_migrations_immutable.py`, `buf lint` and proto breaking check
  when protos change, docs checks, and high-risk data-path disclosure in the
  PR.
- Add/update `docs/evidence/cluster-1.0/E08-volume-migration.md` (created by
  the E08 branch, not present on main yet) only with implemented/tested facts
  and explicit unrun lane gaps.

### 2.2 P6-2 — Replace supervised legacy copy lane (row 10, #1050)

**Required outcome**

- Move core-managed copy operation dispatch/replay/observation to Core-native
  operation projection/status using the existing copy send seam/timeout policy
  where appropriate.
- Make and document an explicit disposition. Preferred bounded disposition:
  core-managed copy operations never enter the legacy lane; the legacy replay
  path/capability advertisement/CP `SupervisedLegacyCopy` lane/metrics are
  fail-closed fenced or removed for core-managed, while explicit
  `authority_mode="legacy"` compatibility behavior is preserved or explicitly
  refused with a typed error and migration note. Existing
  `[orchestrator.legacy_copy]` config must parse deterministically with
  documented semantics, and mixed-version CP/agent capability handling must
  fail closed rather than silently route core-managed copies through legacy
  replay. Preserve ADR-014 wire/schema compatibility (reserve/deprecate
  fields; do not repurpose them).
- Preserve snapshot/clone semantics, idempotency, cancellation, timeout,
  reaping, restart/replay and truthful CP/Core terminal states; no
  accepted-without-dispatch truth gap.
- Do not delete unrelated legacy handlers/reconcilers or claim #1050 closure.

**Proof**

- Unit/integration tests proving core-managed snapshot/clone without the
  legacy lane; replay/restart/idempotency; cancellation/timeout/reaping;
  refusal/terminal truth; capability/metrics/config transition behavior;
  explicit legacy-mode regression or typed refusal; and mixed-version
  capability compatibility.
- Update `docs/specs/ops/legacy-authority-retirement.md` row 10 and
  mode-matrix appropriately; keep #1050 OPEN/NO-GO.

### 2.3 P6-3 — UI UX documentation qualification and screenshot gallery (references #1117, #1133, #1123)

**Required outcome**

- This is a documentation/gallery-only slice. It must not close, qualify or
  change the open status of #1117/#1123/#1133; those remain pending manual
  and human evidence or an explicit maintainer decision.
- Re-run the reproducible UI qualification screenshot harness on a clean tree
  at the reviewed commit and verify the 42 expected captures (PNG signature,
  IHDR dimensions, no blocked/missing files) using the existing runner. If a
  real UI defect is fixed, rerun the harness so `testedCommit`, results and
  screenshots match the final code.
- Add a curated documentation page under `docs/evidence/webui-ux/` showing
  selected actual screenshots for the improved UI: dashboard, inventory,
  instance detail, task detail, migrate dialog, drift panel, mobile/narrow
  widths and both themes. Link it from concrete navigation targets:
  `docs/evidence/webui-ux/evidence.md` and, where appropriate, the docs
  index/README entry that links evidence pages (inspect current docs tree;
  there is no `docs/README.md` at baseline).
- Every image must come from captured artifacts, not mockups. State the
  fixture/mocked BFF scope, fixed clock/dataset, commands, commit, and
  limitations clearly. Do not claim production qualification, human usability
  or WCAG conformance; manual #1123/#1133 evidence remains pending, and color
  contrast is owned by UX02/#1119, not qualified by UX16.
- Fix any real documentation/UI defect uncovered by the run; do not invent
  manual findings or timings.

**Proof**

- Refreshed `docs/evidence/webui-ux/results.json`, journey files and
  screenshots as needed; docs gallery and provenance/caveat text; `make
  docs-check`, `git diff --check`, UI build/check/tests as affected.

### 2.4 P6-4 — Release operations (Stage C, no code)

- Continue rc.23 Stage C day-2+ evidence recording with real observations.
- Do not cut/tag stable, move rc.23 tags/assets or change `release/0.4`
  without a classified blocker/docs decision and explicit `Window restart`.
- Keep stable-promotion prerequisites tracked separately; Phase 6 product
  merges are post-rc.23 and are not qualification evidence for v0.4.0.

### 2.5 P6-5 — First Phase-6 nested-lab test-environment run

**Prerequisites:** implementation PR heads independently reviewed to
`NO FINDINGS` and fresh green CI on the exact head; for lab runs on unmerged
PR heads, record the exact reviewed commit and CI status and do not claim
merged/main qualification. Lab preflight passes; lab nodes isolated from host
rc.23 services; no host service/config replacement.

**Required outcome**

- Preflight/cleanup: verify host network/service/config identity/PIDs and
  `/dev/kvm` state before/after; use only `/tmp/opencode/lab/id_lab`,
  `/tmp/opencode/lab/known_hosts` and lab scripts; record and clean existing
  lab residuals; make per-node backups preserving lab SSH, configs, PKI and
  enrollment before install; ensure node1 meets the agent free-space health
  threshold (Phase 4 left it `Degraded`/`schedulable=false` with 3.4 GiB
  available) or record the condition before placement-dependent lanes.
- Build an exact-commit release artifact from the reviewed implementation
  tree (or exact integration branch commit) using the Node 22 toolchain.
- Reinstall only inside lab nodes; record exact binary/tarball hashes.
- Run bounded first tests supported by the slices that actually landed:
  - E07 portable/export/lease lane checks available on the 2/3-node lab;
  - E08 offline local→NFS copy/verify/start-on-node-b/rollback and a bounded
    kill-mid-copy or restart-recovery case if the NFS/export prerequisites can
    be configured in the lab; keep #870 open until merged PR/tests plus lane;
  - bounded E04 running-VM snapshot/restart/cross-node lane only if the
    supported prerequisites and lab capacity permit; otherwise record E04 as
    deferred with the exact reason;
  - existing bounded lifecycle smoke / #480 entry rows as a regression check;
  - record every refusal, failure, cleanup and unrun row honestly.
- Do not claim live migration, 5-node qualification, E13 scale/chaos,
  bare-metal, HA/DR or production readiness from this lane.

**Proof**

- New evidence record `docs/evidence/cluster-1.0/2026-12-20-phase-6-first-environment.md`
  with exact commit/artifact hashes, commands, raw artifact manifest under
  `/tmp/opencode/lab/evidence/...` (lab-only), pass/fail/gap table, and
  non-claims. Update #480/#869/#866/#893/#870 comments only with actual
  results.

## 3. Execution and review workflow

For each implementation slice:

1. Use one isolated worktree/branch from `origin/main`; implement with a
   subagent in that worktree only.
2. Run targeted checks first, then the repository gates required by the
   touched area (workspace nextest/clippy/doctest/build, UI check/test/build,
   docs-check, `git diff --check`, proto regeneration when touched).
3. Run independent review-loop subagents on the branch; fix every substantive
   finding, rerun affected checks, and repeat until `NO FINDINGS`.
4. Require fresh green CI on the exact PR head before merge; rebase and
   revalidate reviewed slices sequentially when resolving conflicts. Any
   same-account direct merge must follow the documented protect-main
   backup/disable/expected-SHA/restore/verify cycle and verify protection is
   restored.
5. Push the reviewed branch and open a PR with summary, tests, linked issues
   and high-risk disclosure where applicable. Do not merge without the
   documented review/CI process.
6. Record evidence only after it is actually produced from the exact reviewed
   commit.

This process is deliberately review-first: no PR is opened before fixes from
the review loops are applied, and no lab claim is made from a dirty or
unreviewed tree.

## 4. Validation commands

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
node ui/scripts/ux16-qualification.mjs

# Repository gates before opening a PR
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo build --workspace
git diff --check
make docs-check
```

High-risk changes (data-loss/data-protection, lifecycle/authority,
migrations, storage migration, credential/trust) require `CONTRIBUTING.md`
disclosure and linked verification evidence.

## 5. Decisions and constraints

- **Maintainer rulings still needed** for rows 1/3/16 storage-class scope,
  rows 8/9 per-surface dispositions, broader row 4 restore cases, #974
  product policy, #1059 bare-metal gate status, #1028 validator, E14 start
  gate and E03 environment. Phase 6 does not silently decide these.
- **No fabricated human/UI evidence:** #1123/#1133 manual keyboard/screen
  reader and human usability remain pending unless actually run by people.
- **No premature legacy deletion:** row 10 changes must preserve explicit
  legacy compatibility and #1050 stays OPEN/NO-GO until all seven exit
  criteria pass.
- **No capability claims from unit/hermetic/legacy lab evidence:** E04
  running-VM snapshot/restart/cross-node remains unqualified unless its lane
  actually runs; E07 stays interim/unqualified; E08 is offline only;
  E09/E11/E13/E14 remain unqualified; legacy `migration.live` stays fenced;
  E14 remains gated on E09 M4 + E11 key separation.
- **No release branch/tag mutation:** stable `v0.4.0` remains untagged until
  Stage C and all promotion gates complete.
- **Lab hygiene:** work stays under `/tmp/opencode/lab` and isolated
  worktrees; use only the lab key/known_hosts; preserve lab SSH/configs/PKI
  with per-node backups; record existing lab residuals and free-space/health
  conditions; do not replace/modify host rc.23 services, configs or packages;
  preserve host service identity and record before/after comparisons.

## 6. Completion criteria

- P6-0 plan merged/opened as a reviewed docs PR.
- P6-1 E08 port and #893 blockers implemented with tests, independent review
  loop clean, PR opened; E08 evidence truthfully updated; no false lane claim.
- P6-2 row 10 Core-native copy lane implemented/fenced with tests, review loop
  clean, PR opened; retirement checklist updated; #1050 remains open.
- P6-3 UI qualification gallery and refreshed/verified screenshots committed
  with exact fixture/commit/caveat provenance, review loop clean, PR opened.
- P6-5 bounded nested-lab first-environment run executed on the exact reviewed
  tree with evidence/PR and truthful pass/fail/gap ledger.
- No rc.23 tag/asset/status mutation, no stable tag, no fabricated human
  qualification, no unqualified multi-host/ha/scale claim.
