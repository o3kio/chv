# Phase 3 — First implementation slices and nested-virt test environment setup

**Status:** execution plan (2026-12-18), recorded before implementation.
Baseline: `origin/main` at
`b2084a41ed8864610189f2f85dc084a4cd1ddc44` (open-issue audit plan #1135).
This plan does not change `release/0.4`, move any `v0.4.0-rc.23` tag or asset,
close #1050, or claim qualification.

**Execution method:** one worktree/branch per slice, implemented by a subagent,
then reviewed by independent review subagents in loops. Findings are fixed and
re-reviewed until `NO FINDINGS`; only then is the branch pushed and a PR opened.
The host `dev` is the test instance and supports nested virtualization; lab
runs are isolated from the rc.23 Stage C clean installation and are lab-only
evidence.

## 1. Scope of this phase

This is the first actionable implementation wave from the merged audit
(`docs/plans/2026-12-18-open-issues-audit-and-next-phase-plan.md`), not the
whole next-phase roadmap. It deliberately keeps large architecture/copy lanes
out until these slices are reviewed:

| Slice | Branch | Issue | Work | Primary files/area |
|---|---|---|---|---|
| P3-L1 | `fix/cp-admission-without-dispatch` | #1050 (safety slice) | Close CP admission-without-dispatch gaps for `AddDisk`, `RemoveDevice`, `AddNet`, `ResizeDisk`, and `SendGratuitousArp` | `crates/chv-controlplane-service`, retirement docs/tests |
| P3-E14 | `docs/e14-replication-docs` | #1112 (Step 0) | Land reviewed ADR-051/spec/contract/E14/runbook reconciliation on `origin/main` | `docs/**` only |
| P3-UX01 | `feat/ux01-operator-vocabulary` | #1118 | Operator vocabulary, Volumes labeling and progressive-depth design rules | `ui/**`, design/UX specs |
| P3-UX02 | `fix/ux02-theme-contrast-tokens` | #1119 | Semantic surface tokens and light/dark contrast repair | `ui/src/app.css`, shell navigation |
| P3-UX03 | `fix/ux03-tree-ancestors-empty-states` | #1120 | Ancestor-preserving tree search, host navigation controls and truthful empty states | shell tree/nav, pure helper, tests |
| P3-UX05 | `fix/ux05-accepted-vs-terminal-outcomes` | #1121 | Accepted/terminal operation feedback, refresh-failure handling and deduplicated terminal outcomes | mutation store, create/delete/lifecycle callers |
| P3-UX10 | `fix/ux10-lifecycle-actions-confirmation` | #1122 | Unified lifecycle action availability, consequences, confirmations and migration copy | shared action model, VM/sidebar dialogs |
| P3-UX15 | `fix/ux15-shell-accessibility-responsive` | #1123 | Accessible dialogs/focus, semantic mobile navigation and responsive inspector access | shell dialogs/nav, focus primitives, responsive shell |
| P3-LAB | dedicated lab validation worktree | #480 / environment readiness | Stand up/validate isolated nested-virt test environment and run first smoke lane after reviewed implementations | lab harness, evidence (lab-only) |

### Explicitly out of scope in this phase

- L2–L7 retirement work (row 10 copy lane replacement, remaining row 8/9
  effectors, row 4 generation exposure, non-local storage classes, rows 5–6
  Core migration/re-homing, row 15 removal gate).
- WebUI UX-B/C/D operational and fleet issues #1124–#1133 and any Rust BFF
  list-contract change for #1125.
- E07/E08/E09 implementation, #893 recovery blockers, E10/E11/E13, E14 code.
- Editing open issue bodies/metadata beyond PR links/closing references; the
  hygiene corrections in the audit remain follow-up docs/metadata work.
- #974, #1024, #1028, #1059, #1051, #186, #865.
- Any `release/0.4` branch change, successor RC, stable tag, or rc.23 Stage C
  evidence change. Product work stays on `main` branches.

## 2. Work package definitions and acceptance criteria

### 2.1 P3-L1 — fail-closed CP admission for undispatchable operations

**Problem (baseline evidence).** `crates/chv-controlplane-service/src/lifecycle.rs`
accepts and journals `AddDisk`, `RemoveDevice`, `AddNet`, `ResizeDisk`, and
`SendGratuitousArp`, but the orchestrator has no dispatch arm for them on
core-managed nodes (`orchestrator.rs` agent client returns `UNIMPLEMENTED`).
The result is an accepted operation that can never execute. This is a
correctness/truth defect already recorded in
`docs/specs/ops/legacy-authority-retirement.md`.

**Required outcome.**

1. On core-managed authority, reject these requests fail-closed **before**
   journaling/accepting an operation row. Return a structured unsupported
   error (not an accepted ack, not a stuck `Accepted` row, no orphan task).
   Keep the behavior consistent across the five surfaces and across gRPC/BFF
   callers. Do not invent a Core dispatch implementation for capabilities that
   have no supported caller in this slice.
2. Preserve intentionally supported legacy behavior where it exists; do not
   delete handlers, reconcile arms, proto fields, or gate variants. If code
   inspection shows a surface has an existing safe dispatch path or is already
   rejected at another layer, document that evidence and test the actual
   behavior rather than adding a duplicate guard.
3. Audit the other lifecycle admission methods adjacent to these surfaces for
   the same admission-without-dispatch pattern; report any additional gap in
   the PR/retirement doc without silently expanding scope beyond a tested,
   reviewable fix.
4. Add behavioral tests proving: core-managed request refusal occurs with no
   operation/task row or accepted ack; legacy behavior remains as intended; and
   admission/dispatch coverage stays aligned with the documented matrix.
5. Update `docs/specs/ops/legacy-authority-retirement.md` with the disposition
   and keep #1050 OPEN/NO-GO (do not close a row or claim retirement).

**Proof.** Targeted `cargo check/test/clippy -p chv-controlplane-service`;
any affected BFF tests; full workspace gates before merge; review loop to no
findings.

### 2.2 P3-E14 — ADR-051 replication design reconciliation (docs only)

**Problem.** #1112 references ADR-051, replication spec/contract, the E14 epic
and runbook updates that are absent from `origin/main`; local commits
`b05a4f89` and `a519e436` contain the work but are not on `origin/main`.

**Required outcome.**

1. Rebase/port the reconciled design-only docs onto `origin/main` without
   claiming any E14 implementation or qualification. Include ADR-051,
   `docs/specs/cluster/control-plane-replication-spec.md`,
   `docs/specs/contracts/chv-control-plane-replication-v1.md`,
   `docs/plans/epics/cluster-1.0/E14-control-plane-replication.md`, amended
   ADR-011/029/030/034/035/036 etc. as needed, runbooks, and index/README/
   compatibility links.
2. Reconcile against current `origin/main` release truth: do **not** rewrite
   rc.23 Stage C status, support-matrix evidence, current-status/status.yaml
   facts, or unrelated post-audit changes into stale local-commit versions.
   Preserve current main's release/PIPELINE truth and only make E14 design
   changes that are accurate at baseline.
3. Keep E12/HA-lite clearly superseded by E14 in design docs where the
   reconciled local docs do so; preserve E13 dependency metadata alignment.
4. Pass `git diff --check`, `scripts/check-adr-identifiers.py`,
   `scripts/check-docs-links.py` (including targeted release/spec dirs), and
   `make docs-check`. Check no accidental changes to code, generated release
   status facts, tags, or evidence claims.

**Proof.** Docs checks above plus review loop to no findings; a diff audit
that every changed path is documentation/contract text and no qualification
claim was invented.

### 2.3 P3-UX01–P3-UX15 — six independent WebUI P1 foundations

Each issue is implemented on its own branch from `origin/main` and reviewed
independently. Shared shell files may change on multiple branches; do not try
to merge them in this phase unless coordinated, and keep each PR scoped to its
issue. Each implementation must satisfy the acceptance criteria in its issue
body and the campaign invariants:

- cloud/Hosts/Instances/Volumes/Networks/Images/Tasks/Events/Alerts
  taxonomy; routes/API identifiers stay compatible;
- desired state, observed state, guest health and observation freshness remain
  distinct; no invented progress, rollback, cold/live migration or capability
  claims;
- all WebUI mutations keep using `mutateWithRefresh()`; no direct
  `refreshAll()`/`invalidatePattern()` in page components;
- Svelte components stay under the size limit; existing tests and #799
  guardrails remain intact;
- update governing ADR/spec text when changing a design decision; use
  behavioral tests rather than snapshots that mirror implementation.

Per-slice validation baseline:

- **UX01 #1118:** UI unit/check/build; copy/accessibility inspection;
  Playwright navigation/empty-state checks where practical; docs link/ADR
  checks for edited specs; screenshots/before-after if a visual surface is
  changed.
- **UX02 #1119:** computed contrast table for light/dark and desktop/mobile,
  axe/Playwright representative pages both themes, theme persistence/system
  preference behavior, UI check/test/build.
- **UX03 #1120:** pure nested tree-filter/model unit tests, Playwright
  multi-host/unassigned/keyboard/refresh/no-result cases, UI check/test/build.
- **UX05 #1121:** mutation unit tests for accepted/rejected/terminal/ambiguous
  and refresh-failure/dedup cases, Playwright pending→success/failure and
  refresh-failure flows, UI check/test/build; do not change lifecycle
  authority or backend contracts unless proven necessary and tested.
- **UX10 #1122:** action-model matrix unit tests (running/stopped/paused/
  unknown/failed, pending, roles/capabilities), Playwright both deletion
  entry points, force power-off, migration/drain copy, UI check/test/build;
  verify retention copy against actual BFF/CP contracts.
- **UX15 #1123:** Playwright real keyboard/focus/axe dialogs, mobile drawer and
  responsive 1440/1280/1024/390 + 200% zoom/reflow checks, focus-visible and
  semantic navigation; document any manual screen-reader/human evidence as
  pending if not actually performed; UI check/test/build.

Frontend environment note: host system Node is v18.19.1 while `ui/package.json`
requires `>=22.17`; use a downloaded Node 22.17+ toolchain for UI checks and
record the version used. Install dependencies once per worktree as needed;
do not commit `node_modules` or generated caches.

### 2.4 P3-LAB — first test-environment readiness and smoke

The current host `dev` is a nested-KVM L1 guest (`/dev/kvm` present,
nested virtualization supported). The existing rc.23 clean-install services
and `/etc/chv`/`/var/lib/chv` Stage C state must not be modified or stopped
for this phase's lab tests.

After the implementation slices have been reviewed/fixed and their branches
are ready for PR opening (or merged per follow-up instruction):

1. **Preflight:** verify `/dev/kvm`, nested `svm`/`npt`, `qemu-system-x86_64`,
   cloud-hypervisor binaries, disk/RAM headroom, and that the lab networks
   (`br-lab-*`, `192.168.122.0/24`, `192.168.123.0/24`, `10.77.0.0/24`) do not
   collide with host `eth0`/`10.1.199.0/24`. Follow
   `docs/labs/nested-lab.md`; keep lab files under `/tmp/opencode/lab` and use
   a lab-only SSH key.
2. **Environment boot:** prepare/reuse the three nested L2 nodes
   `node1`/`node2`/`node3`, confirm nested KVM inside a node, and prove an L3
   guest boots with Cloud Hypervisor. If image/tool prerequisites are missing,
   record the exact blocker rather than claiming a lane ran.
3. **First smoke:** use a package/binary build of the reviewed implementation
   state in a local integration worktree (or baseline if branches are not yet
   integrated) to run the safe entry smoke: control-plane/agent enrollment,
   lifecycle create/start/stop/delete, and a workload-level refusal check for
   the L1 unsupported surfaces where that lane can observe them. Do not run
   destructive host-level package replacement over the rc.23 Stage C install;
   keep lab nodes isolated.
4. **Evidence boundary:** every result is **nested-KVM lab evidence** only.
   Record commands, commit under test, pass/fail/gaps and non-claims. Do not
   transfer evidence to rc.23, stable promotion, bare-metal, multi-host
   production, or KVM-hardware qualification. If recorded in docs, use a
   separate evidence file/branch/PR after the lane; never edit rc.23 evidence
   or release status to look green.

## 3. Execution protocol

1. Create each branch/worktree from `origin/main` at the recorded baseline.
   Keep paths short (process tests embed working directory into Unix socket
   paths); do not commit unrelated files.
2. Implementation subagent: read the issue/plan and bounded surrounding code,
   implement code/docs/tests, run targeted validation, commit signed to the
   branch, and report exact files/commands/results. Do not open the PR yet.
   If something is impossible without a product decision, stop and report the
   blocker instead of inventing behavior.
3. Review subagent(s): independently review correctness, failure modes,
   security/high-risk rules, test quality, claim accuracy and scope; return
   ranked findings with file/line references. Fix every confirmed finding on
   the branch, rerun affected checks, and re-review until the reviewer reports
   no findings. Do not hand-wave or "defer" a real correctness/claim issue.
4. Only after `NO FINDINGS`, push the branch and open a PR with summary,
   validation commands/results, linked issue, explicit non-claims and any
   required high-risk disclosure. PRs stay open in this phase; merging is a
   separate step after CI/reviewer checks are observed.
5. Preserve strict qualification discipline: code-supported/unqualified vs
   lab/CI/container/KVM-qualified vs unsupported/absent must remain explicit.
   Never transfer evidence between candidates, branches, or environments.
6. For direct same-account merges if directed, use the documented temporary
   ruleset backup/disable/restore cycle and verify normalized protection
   fields match the backup; never leave protection disabled.

## 4. Validation ladder and completion criteria

Targeted first, then widen to the repository gate before merge:

```bash
# Rust slice (L1)
cargo check -p chv-controlplane-service
cargo test -p chv-controlplane-service
cargo clippy -p chv-controlplane-service --all-targets -- -D warnings
cargo fmt --all -- --check
# full gate before merge (short checkout path for process tests)
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo clippy --workspace --all-targets -- -D warnings

# Docs slice (E14)
git diff --check
python3 -B scripts/check-adr-identifiers.py
python3 -B scripts/check-docs-links.py
make docs-check

# UI slices
PATH="/tmp/opencode/node22/bin:$PATH" npm --prefix ui run check
PATH="/tmp/opencode/node22/bin:$PATH" npm --prefix ui test
PATH="/tmp/opencode/node22/bin:$PATH" npm --prefix ui run build
# targeted Playwright/axe cases added for the affected slice
```

Completion for this phase means:

- P3-L1, P3-E14 and P3-UX01/02/03/05/10/15 each have a reviewed branch with
  no outstanding findings and an open PR (or an explicit documented blocker);
- no change to `release/0.4`, rc.23 tags/assets/evidence, stable status, or
  unrelated roadmap items;
- P3-LAB has a truthful environment preflight and first-smoke record (or a
  precise blocker), clearly labelled lab-only; and
- `main` remains unchanged except for this plan (until PRs are merged later)
  and the rc.23 Stage C window remains untouched.
