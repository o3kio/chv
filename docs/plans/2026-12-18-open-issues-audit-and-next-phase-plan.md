# Open Issues Audit and Next-Phase Plan

**Status:** proposed execution plan (2026-12-18). Planning only; no product,
runtime, release-branch, tag, or evidence change is made by this document.

**Baseline:** `origin/main` at `0aa65e2d8b6b34de59c53ddde2951cfa3142976b`
(`test(retirement): audit Row 8/9 legacy disposition (#1134)`), with **35 open
issues** and **no open pull requests** at audit time. The live
`v0.4.0-rc.23` artifact remains the only Stage C candidate.

**Sources checked:** GitHub open issues and issue comments; `origin/main` code
and docs; `docs/release/status.yaml`; `docs/release/current-status.md`;
`docs/release/v0.4.0-rc.23-support-matrix.md`;
`docs/release/release-process.md`; `docs/release/PIPELINE.md`;
`docs/specs/ops/legacy-authority-retirement.md`;
`docs/specs/adr/050-retire-legacy-authority.md`;
`docs/plans/2026-11-05-v0.4.0-field-qualification.md`;
`docs/plans/2026-12-15-phase-2-issue-closure-and-first-environment.md`; and
the open E-epic/WebUI issue bodies and dependency graph.

## 1. Executive assessment

1. **The release track is time-gated, not code-blocked.** `v0.4.0-rc.23`
   is published, its exact-tag real-KVM 6/6 (run `50303508733`) and
   fresh-host 4/4 (run `50313279730`) lanes passed on the immutable tag, and
   a clean install of the published artifact opened the fresh 21–30 day Stage
   C window at `2026-12-18T15:00:19Z` (day 1 recorded). The window is **open,
   not complete**; earliest possible close is `2027-01-08` (30-day target
   `2027-01-17`). Stable `v0.4.0` remains untagged. No open issue is a newly
   identified rc.23 blocker; only classified blocker-class or lane-only/docs
   backports may touch `release/0.4`, with an explicit window-restart
   decision.
2. **Legacy-authority retirement remains the top P1/pre-production
   engineering track on `main`.** #1050 is OPEN and NO-GO. Recent rows
   1 (local-only), 3 (local detached raw), 4 (narrow stopped-VM), 7, 16
   (local detached raw growth-only), 17, and 8/9 disposition/audit have
   reduced the gap, but non-local/attached classes, broader restore cases,
   rows 5–6, row 8/9 remaining effectors, row 10 copy replay, and row 15 remain
   open. A concrete safety defect is already documented:
   `AddDisk`, `RemoveDevice`, `AddNet`, `ResizeDisk`, and `SendGratuitousArp`
   are accepted/journaled by CP lifecycle admission but have no orchestrator
   dispatch arm on `core-managed`.
3. **The WebUI UX campaign (#1117) is the main parallel product track.**
   Sixteen children were opened on 2026-12-18 with explicit priorities and
   native dependency edges. The P1 foundations (#1118, #1119, #1120, #1121,
   #1122, #1123) are independent and can start immediately; operational and
   P2 surfaces follow their dependencies; #1133 is the final qualification
   gate. This work does not require or justify a release-branch change.
4. **Cluster-1.0 work has a concrete next cluster priority.** Finish E07
   evidence and integrate the #1099 portable export registry into E08's
   unmerged branch, close #893's three blockers, then add the package/lab
   lanes. E09's core-managed `migrate_vm`/re-homing path (also retirement
   rows 5–6) is still unimplemented; the existing E09 lab lane ran in
   `legacy` and is not a core-managed qualification. E03 remains explicitly
   deferred pending real VLAN/uplink isolation lanes; E10/E11/E13 depend on
   earlier epics.
5. **E14 (#1112) cannot be implemented against `origin/main` yet.** Its body
   references ADR-051, the replication spec/contract, E14 epic, and updated
   runbooks that are present only in unmerged local documentation commits and
   are absent from `origin/main`. The first E14 action must be a reviewed
   docs/contract landing and reconciliation PR before any code is planned or
   claimed.
6. **Issue hygiene needs a small, explicit correction pass.** Several open
   issue bodies/comments are now behind `main` or contradict current docs:
   #866 (core-managed stopped-volume snapshot/clone and post-cut
   delete/restore slices are ahead of its body), #869/#893 (portable
   `export_ref` registry #1099 is on `main`; #893's blocker wording still
   says E07 has not delivered it), #871 (core-managed migration remains
   unimplemented while the lab lane was legacy), #875 (E14 supersedes E12 and
   must be reflected in E13's dependency list), and #1112 (missing referenced
   docs on `origin/main`). These are docs/issue-metadata updates, not
   close-by-prose.

## 2. Release and qualification track (time-gated)

This is a **separate, non-code workstream**. Product work continues on
`main` and does not enter rc.23 or the stable branch unless explicitly
classified as a blocker-class/docs backport with a window-restart decision.

### R1. Operate the rc.23 Stage C window

- Keep the clean-installed rc.23 host on the published artifact; record
  day-2+ evidence on a regular schedule in the qualification evidence area.
  Do not fabricate or pre-record future days.
- Track zero blocker-class defects. A blocker-class defect requires a
  successor RC on `release/0.4` (classified blocker backport or classified
  docs/lane-only change plus an explicit `Window restart` decision); never
  move the rc.23 tag or transfer evidence.
- Prepare the day-2+ check set from the field plan and rc.23 day-1 record:
  lifecycle create/start/stop/restart/delete, desired/observed convergence,
  restart/recovery checks, resource-leak/drift checks, and disclosed
  residuals from the day-1 record.
- Reconfirm `releases/latest` remains stable `v0.3.0` and rc.23 remains a
  pre-release. No stable tag before the window completes.

### R2. Close stable-promotion prerequisites

- Record the planned window close date only after the minimum 21 days
  (`2027-01-08`) and preferably the 30-day target (`2027-01-17`), with the
  exact evidence set and no unresolved blocker-class defects.
- Complete and record the **second-custodian key recovery** for release key
  `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`; this is a stable
  promotion gate, not an rc.23 artifact edit.
- Prepare the docs-only stable-prep delta allowed by the final-RC drift gate
  (`docs/**` + `CHANGELOG.md` only); keep product code out of stable-prep.
- After stable publication, perform the post-stable installer truth update
  (including the fallback flip documented in the field plan). Do not do it
  before stable.

### R3. Stable exit checklist

Stable `v0.4.0` may be tagged only when all of the following are recorded:
passing exact-tag lanes on the candidate tag (rc.23's passed; any successor
needs its own), the artifact-specific support matrix, a completed 21–30 day
Stage C window opened by a clean install of the published artifact, zero
blocker-class defects, the stable promotion gate including second-custodian
key recovery, and the final drift check. Until then the truthful status is
**unqualified pre-release, window open**.

## 3. Open issues audit

### 3.1 Disposition summary

| Bucket | Issues | Disposition |
|---|---|---|
| Release/qualification time gate | Stage C/stable work (tracked in release docs), #1059 (hardware-dependent qualification gap) | R1–R3; #1059 is not in the current promotion gate and remains a disclosed post-v0.4.0 bare-metal/reboot gap unless maintainers elevate it. |
| Legacy-authority retirement (P1/pre-production) | #1050 | Top main engineering workstream; next slices in §4.1. |
| WebUI UX campaign | #1117, #1118–#1133 | Parallel UI workstream; exact dependency order in §4.2. |
| Cluster-1.0 epics | #869, #893, #870, #866, #871, #872, #873, #875, #865, #480, #1112 | E07/E08/E09 first; E04 residual scope; E14 docs first; E03 environment-deferred; E10/E11/E13 gated; #480 umbrella. |
| Post-stable hardening/data-protection | #974, #1024, #1028 | Explicitly deferred past stable; do not put them in stable-prep or rc.23. |
| Refactor | #1051 | Schedule as low-risk modularization; coordinate to avoid conflicts with retirement edits; not a release blocker. |
| Backlog | #186 | Awaiting product rulings/fixture access; not a v0.4.0 or cluster-1.0 dependency. |

### 3.2 Full open-issue audit (35 issues)

Statuses below are verified against the issue bodies/comments and the current
`origin/main` baseline. “Next” is a recommendation, not a closure claim.

| Issue | Labels / priority | Verified state at baseline | Next-phase disposition |
|---|---|---|---|
| #186 | enhancement | VMware assessment/import design proposal only; no code; awaiting rulings on adopt/defer, naming, live vCenter scope, fixture source. | Keep backlog. Require product rulings and a vSphere fixture before any implementation; not a v0.4.0/cluster-1.0 dependency. |
| #480 | enhancement, p2, testing | Partial #480 entry smoke passed rows 1,2,4,6,7,8,9; rows 3/5 partial, row 10 refusal-only, row 11 fabric gap; E07/E08/E09 lanes and failure legs remain. | Keep umbrella open. Re-run an expanded lab smoke after E07/E08/E09 and lane-driven fixes; E13 owns the formal failure matrix. |
| #865 | p2, pre-production | E03 explicitly deferred; no realization code; needs live 3/5-node VLAN/uplink isolation and MTU/packet-proof lanes. | Stay deferred until real uplinks/runner and negative isolation lanes are available; do not half-build a security-sensitive feature. |
| #866 | p2, pre-production | Core-managed stopped-volume `SnapshotVolume`/`CloneVolume` and truthful CP status are merged/lab-exercised; remaining running-VM `SnapshotVm`, mid-copy restart recovery, 5-node, cross-node attach/denial; post-cut row 3/4/17 work is on `main` but not rc.23. | Update issue body/comment to current `main` state; define next E04 slice (running-VM snapshot/restart recovery/5-node) and keep E11 dependency explicit. |
| #869 | p1, pre-production | Interim `nfs` class and three-host nested-KVM lane exist; #1099 portable export registry/resolver is on `main` post-rc.23; remaining 5-node lane, lease-acquire race/cross-host attach, nonzero-`fsid`/different-mount-portability evidence. | Top cluster priority with #893: integrate #1099 into attach/detach/re-home; run lease-race and portable-locator lanes; record evidence and keep unqualified tier until proven. |
| #870 | p2, pre-production | E08 substrate exists on unmerged `feat/e08-volume-migration`; not PR-ready; blocked by #893's three issues. | Rebase/port onto `main` after #1099; close #893 blockers, then open PR, tests, and nested-lab lane. |
| #871 | p1, pre-production | E09 lab lane merged but ran `legacy`; core-managed `migrate_vm`/`cancel_migration` fail closed unimplemented; CP core migration/re-homing lane absent; migration.live fenced on legacy. | Requires Core migration/re-homing design + Row 5/6 work, node2 signing secret, portable NFS; do not claim qualification from the legacy lane. |
| #872 | p2, pre-production | E10 not started; depends on E09 evacuation and E07 storage-class skew. | Blocked on E09/E07; stay deferred and preserve dependency metadata. |
| #873 | p2, pre-production | E11 remains hard-fenced (`501 NOT_IMPLEMENTED`); depends on E04 local primitives and E07 NFS/lease snapshot/clone/restore RPCs. | Do not un-fence until E04/E07 and the E11 criteria pass; keep operator-disclosure truth during next phase. |
| #875 | p2, pre-production | E13 terminal hardening/scale/chaos/field qualification not started; body dependency list predates E14 replacing E12. | Update E13 dependency metadata to include E14/supersession of E12 and keep as terminal gate after epics. |
| #893 | p2, pre-production | E08 follow-up blockers: no portable locator/`storage_pool_ref` swap, committed-final recovery after restart, crash between accept and lease acquisition. #1099 adds `export_ref`/registry/resolver on `main` but E08 branch integration/recovery is still outstanding. | Make this the concrete E08 integration issue; update blocker wording to reflect #1099 and close each blocker with tests before E08 PR. |
| #974 | bug, p2, data-protection | #1015 release half fixed; never-materialised boot row remains orphaned after failed create/delete; Option A design recorded; #1080 added Core `DeleteVolume` post-rc.23; #792 retention unchanged; post-stable decision pending. | Post-stable data-protection slice: decide delete-row/tombstone policy, prove artifact absence/cleanup, implement safe idempotent reclaim with lease veto/delete-first/partial-materialisation regressions. Not a v0.4.0 blocker. |
| #1024 | p2, dependencies | `serde-saphyr` 3.x migration deliberately deferred past v0.4.0; Dependabot 3.x ignore in #1025; numeric-contract decision and consumer audit pending. | Separate post-stable PR; decide numeric contract, update YAML contract/tests/BFF parse rendering, remove ignore rule. |
| #1028 | p2, security, pre-production | Option B (`User=chv` + sandbox) is shipped for v0.4.0; option A dedicated `chv-stord` user requires permission-contract migration, access tests, named hardware validator, and a new RC/Stage C window. | Post-stable high-risk isolation track; do not bundle with stable-prep; require named hardware validator and migration/qualification plan before merge. |
| #1050 | p1, pre-production | OPEN, NO-GO. Rows 2/7/17 closed and rows 1/3/4/16/local-qualified slices landed on `main`; open rows 1 non-local, 3 non-local/qcow2/attached, 4 broader cases/UI generation exposure, 5, 6, 8, 9 other effectors, 10, 15; row 8/9 audit #1134 merged. | Main P1 track. Next slices: CP admission-without-dispatch fix, row 10 copy-lane replacement, row 8/9 dispositions, row 4 generation exposure, storage/class dispositions, rows 5/6 design, row 15 gate. See §4.1. |
| #1051 | p2 | Oversized production modules remain (`orchestrator`, `agent_server`, `process`, `reconcile`, `cellhv-core-store`, `chv-agent main`); no behavior change required. | Low-risk split sequence coordinated with retirement/UX; start with test extraction/observe-only or core-store modules; one PR per file; full gates. Not a release blocker. |
| #1059 | p2, testing, pre-production | No bare-metal KVM, host reboot, or power-cut evidence; support matrix discloses these as not claimed; issue says it blocks a stable production claim. | Resolve gate ambiguity: current v0.4.0 path treats this as disclosed non-claim. Without a funded bare-metal runner/power control, track as post-v0.4.0 production-hardening gap; if elevated to a gate, update promotion plan and do not claim it. |
| #1112 | p2, security, data-protection, pre-production | E14 active-passive CP replication is a new epic; **references ADR-051/spec/contract/runbook paths absent from `origin/main`** (only unmerged local docs commits contain them); no implementation claimed. | First land a reviewed docs/contract/ADR reconciliation PR on `main` from `origin/main`; then implement prerequisite identity/epoch/trust + adoption, local snapshots/bundles, receiver, streaming, S3, promotion, UI/CLI, evidence. Not a v0.4.0 blocker; high-risk. |
| #1117 | enhancement (epic) | WebUI UX campaign planning only; 16 native children and 44 dependency edges; no implementation or usability qualification claimed. | Track as parallel UI program in the dependency order below; keep capability backlog separate and evidence truthful. |
| #1118 | enhancement, p1 (UX01) | Planned: vocabulary/progressive-depth rules; no code. Independent. | UX foundation phase; update specs/copy/nav metadata first, coordinate shared shell files with UX02/03/15. |
| #1119 | p1 (UX02) | Planned: light/dark contrast semantic tokens; independent. | UX foundation phase; rendered contrast/a11y checks in both themes. |
| #1120 | p1 (UX03) | Planned: ancestor-preserving tree search and truthful empty states; independent. | UX foundation phase; pure helper tests + e2e navigation cases. |
| #1121 | p1 (UX05) | Planned: accepted vs terminal outcome feedback; independent. | UX foundation phase; blocks UX07/UX06/UX04/UX09/UX11/UX12. |
| #1122 | p1 (UX10) | Planned: unified lifecycle action availability/consequences/confirmations; independent. | UX foundation phase; inspect actual retention/reclaim contracts before copy; migration gating stays capability-driven. |
| #1123 | p1 (UX15) | Planned: dialog/navigation/responsive accessibility; independent. | UX foundation phase; fixes aria-hidden modal defect, focus trap, nav roles, narrow-width inspector. |
| #1124 | p1 (UX07) | Planned after #1121: observation freshness/live-update status. | UX operational phase; preserve desired/observed/unknown separation and stale-cache truth. |
| #1125 | p1 (UX08) | Planned after #1118: dataset-wide pagination/filter/sort/counts; needs Rust BFF list contract work first. | Split backend contract PR then UI PR; realistic 120-record fixtures and full-dataset semantics. |
| #1126 | p1 (UX06) | Planned after #1121/#1123: persistent task tray and deep-linkable task detail. | UX operational phase; reuse existing task-get/stream; fix legacy `/operations/{id}` links. |
| #1127 | p2 (UX04) | Planned after #1118/#1120/#1123: unify search and command entry point. | UX operational phase after foundations; truthful resource search vs navigation commands. |
| #1128 | p1 (UX11) | Planned after #1118/#1121/#1122/#1123: guided/recoverable provisioning. | UX operational phase; preserve failed-prerequisite state, explicit defaults, operation handoff. |
| #1129 | p2 (UX09) | Planned after #1125/#1122/#1121/#1126/#1123: bounded bulk Start/Graceful Shutdown. | UX fleet phase; per-resource outcomes, no atomicity claim, no extra capabilities. |
| #1130 | p2 (UX12) | Planned after #1118/#1126/#1124/#1122/#1123: consistent detail/relationships/progressive depth. | UX fleet phase; fix lost volume links and responsive inspector access. |
| #1131 | p2 (UX13) | Planned after #1118/#1126/#1124/#1125: actionable fleet triage. | UX fleet phase; dashboard hierarchy is a hypothesis to validate, not a claimed defect fix. |
| #1132 | p2 (UX14) | Planned after #1118/#1126/#1124/#1123: guided architecture designer plan/apply/drift. | UX fleet phase; keep designer distinct from normal infrastructure workflow. |
| #1133 | p2, testing (UX16) | Planned final qualification after all children; reproducible browser/workflow/human evidence pending; no live study performed. | UX qualification phase; prepare harness/fixtures/baseline early; final claims only after real results; mocked tests are not production proof. |

### 3.3 Issue metadata/hygiene actions

These are recommended maintenance edits (not closure-by-prose):

1. Update #866/#869/#871/#893/#875 bodies or status comments to match current
   `main` evidence and dependencies; do not close any issue until its
   acceptance criteria are met.
2. Reconcile #1112's missing referenced docs by landing the reviewed design
   docs on `origin/main`; then re-check issue dependency metadata.
3. Keep #974/#1024/#1028 labeled/deferred post-stable and out of
   release-branch scope.
4. Add a note to #1059 clarifying its relationship to the documented
   v0.4.0 promotion gate versus a post-v0.4.0 production-hardening claim.
5. After each merged slice, comment with commit/tests/evidence and update the
   retirement checklist or issue status in the same review loop.

## 4. Next-phase execution plan

### 4.0 Sequencing rule

Run four parallel tracks with non-overlapping ownership: **R** (release
operations, time-gated), **L** (legacy authority), **U** (WebUI UX), and
**C** (cluster epics). Product work stays on `main`; only blocker/docs
backports touch `release/0.4`. Each implementation item uses a focused branch
from `origin/main`, a plan scope, targeted validation, review until no
findings, and the repository full gate before merge.

### 4.1 Track L — legacy authority retirement (#1050), P1/pre-production

Order by safety and dependency, not by deletion count:

**L1. Close CP admission-without-dispatch gaps (first, correctness/truth).**
- Affected: `crates/chv-controlplane-service/src/lifecycle.rs`,
  `orchestrator.rs`, BFF/tests and `docs/specs/ops/legacy-authority-retirement.md`.
- `AddDisk`, `RemoveDevice`, `AddNet`, `ResizeDisk`, and
  `SendGratuitousArp` are accepted/journaled but have no orchestrator
  dispatch arm. Decide and implement a **fail-closed unsupported disposition**
  before journaling on core-managed nodes (no supported caller exists), or an
  explicit safe dispatch/Core path if a caller is justified. Keep legacy
  behavior only where intentionally supported.
- Exit: pre-journal refusal/terminal behavior tests, no stuck Accepted rows,
  retirement doc updated; no route/UI deletion assertion without evidence.

**L2. Replace the supervised legacy copy lane (row 10).**
- Move copy operation dispatch/replay/observation to Core-native operation
  projection/status; remove or fence `legacy_copy_replay_v1` capability and
  `[orchestrator.legacy_copy]` use after compatibility; preserve wire/schema
  compatibility per ADR-014 and existing copy operation semantics.
- Exit: core-managed snapshot/clone operation lifecycle tests without the
  legacy lane, replay/restart/idempotency coverage, metrics/capability tests,
  and explicit compatibility decision for legacy nodes.

**L3. Row 8/9 remaining effector dispositions and implementations.**
- Start with an explicit per-surface decision using #1134's `Row89Effector`
  table: implement Core operation/API where a supported workflow needs it,
  or record intentional unsupported disposition and remove caller/handler
  only after the caller path is gone. Preserve `apply_network_policy` as the
  shared carve-out; do not delete it blindly.
- Priority surfaces: network lifecycle/`AttachNetwork`/`DetachNetwork`
  against E03/E09 needs; `power_button_vm`, `coredump_vm`, `update_overlay`,
  `apply_node_desired_state`, `apply_network_desired_state`,
  `apply_volume_desired_state`, `cancel_migration`, and `send_gratuitous_arp`.
- Exit: each row 8/9 surface has code/test evidence or an explicit
  unsupported disposition and removed caller; no false capability/RPC claim;
  row 8/9 docs/checklist updated. Do not delete legacy handlers until their
  row is dispositioned and the removal gate permits.

**L4. Row 4 generation exposure and remaining restore qualification.**
- Add a supported read-only way to obtain VM `desired_generation` (BFF/CLI/UI
  contract as appropriate) or explicitly document/close the UI gap; keep
  positive matching `expected_generation` fencing and fail-closed behavior.
- Then decide/implement broader snapshot-restore cases or explicitly
  disposition them; keep row 4 and row 3 open until linked code/test evidence
  covers them.

**L5. Storage-class dispositions (rows 1, 3, 16 and E07/E08 dependencies).**
- Decide whether non-local `lvm`/`ceph`/`iscsi`/`nfs` create/resize/restore
  get backend-qualified Core implementations or an explicit unsupported
  disposition; do not claim all-class retirement from the local slices.
- In parallel, use #1099/E07's `export_ref` resolver for portable placement;
  this unblocks #893/#870 and keeps NFS/portable storage out of unverified
  claims.

**L6. Rows 5–6 migration/re-homing and drain semantics.**
- Design Core migration/re-homing operation model and CP orchestration for
  core-managed nodes (also E09), including drain/re-home failure/rollback
  semantics. Until implemented, keep explicit operator procedure and
  fail-closed behavior; do not imply automatic evacuation exists.
- Reuse the retirement-safety invariant: `migration.live` stays fenced on
  legacy; no qualification is transferred from the legacy E09 lab lane.

**L7. Row 15 release/removal gate.**
- Ship the deprecation/migration guidance in published release notes for at
  least one published minor release (verify what v0.4.0 release notes carry
  when promoted), update the compatibility/rollback matrix to remove legacy
  as a rollback target only when true, and record the maintainer removal
  decision/date/go-no-go evidence. Target remains `2027-06-30`; no removal is
  claimed by this plan.

**#1050 exit criteria remain the seven mode-matrix criteria** (core-managed
qualified default; no supported dependency on legacy RPCs; adapters
replaced/dispositioned; executor gaps closed/dispositioned; deprecation
shipped in a released minor; rollback matrix updated; maintainer decision
recorded). No legacy handler, reconciler arm, adapter, copy lane, proto/gate
field, or `AgentAuthorityMode` variant is deleted in this planning phase.

### 4.2 Track U — WebUI UX campaign (#1117)

Start P1 foundations in parallel with Track L; coordinate shared shell/action
files.

| UX phase | Issues and order | Required evidence/gates |
|---|---|---|
| UX-A Foundations (P1, independent) | #1118 UX01, #1119 UX02, #1120 UX03, #1121 UX05, #1122 UX10, #1123 UX15 | Focused UI helper/component tests; rendered a11y/contrast checks in light/dark; Playwright navigation/dialog cases; no backend contract changes unless justified. |
| UX-B Operational surfaces | #1124 UX07 after #1121; #1125 UX08 after #1118 + separate Rust BFF list filter/sort/pagination contract PR; #1126 UX06 after #1121/#1123; #1127 UX04 after #1118/#1120/#1123; #1128 UX11 after #1118/#1121/#1122/#1123 | Realistic 120-record fixtures, desired/observed/unknown states, stale/reconnect data, full-dataset counts/filter/sort, task deep links; `cargo check/test/clippy -p chv-webui-bff` when BFF changes. |
| UX-C Fleet and depth (P2) | #1129 UX09, #1130 UX12, #1131 UX13, #1132 UX14 after their listed dependencies | Bounded Start/Graceful Shutdown only for bulk; per-resource outcomes; truthful capability/retention copy; detail relationship links and narrow-width inspector; designer plan/apply/drift guidance. |
| UX-D Qualification | #1133 UX16 after all children | Reproducible scripts/fixtures/baseline prepared earlier; screenshots at 1440/1280/1024/390px and zoom/reflow; manual keyboard/screen-reader and human usability sessions where available; report sample limits and mark pending if not run. |

Rules from #1117 remain binding: accepted taxonomy Cloud/Hosts/Instances;
preserve state model and #799 regressions; reuse existing task/get,
monitoring, console, placement, and designer diagnostics; do not invent
progress percentages/freshness/rollback/live-migration capability; use
`mutateWithRefresh()` for all WebUI mutations; keep Svelte components under
the size limit; high-risk changes require CONTRIBUTING disclosure; no
production capability claim from mocked tests.

### 4.3 Track C — cluster-1.0 and epics

**C1. E07 portable NFS and lease evidence (#869, #893, #1099).** Integrate
the merged portable export registry/resolver into attach/detach and E08
placement; exercise cross-host/different-mount-path and nonzero-`fsid`
identity; close lease-acquire race and cross-host attach evidence; run
5-node lane when available. Keep `[CODE-SUPPORTED, UNQUALIFIED]` until the
specific lanes pass.

**C2. E08 offline volume migration (#870, #893).** Rebase the existing
`feat/e08-volume-migration` work onto `origin/main`, replace the locator
swap with the #1099 export/placement contract, add committed-final recovery
and accept-to-lease recovery, and add tests for crash/restart paths before
opening a PR. Then record the lab lane; no production claim until evidence.

**C3. E04 residual scope (#866).** Update the issue to current `main`, then
choose the remaining closure slice(s): running-VM snapshot/resume semantics,
mid-copy/restart recovery, 5-node/scale and cross-node attach/denial. Keep
E11 gated on E04/E07 criteria.

**C4. E09 core-managed migration and E10/E11/E13.** E09 needs Core
migration/re-homing plus E07/portable NFS/node2 signing-secret setup and
E03/network needs as applicable; the legacy lab lane does not qualify it.
E10 stays blocked on E09/E07; E11 stays hard-fenced until E04/E07 and its
own restoration-validation criteria pass; E13 is the terminal qualification
gate after epics. Update #875's dependency metadata for E14 superseding E12.

**C5. E14 control-plane replication (#1112).** Step 0: land a reviewed
documentation/ADR-contract reconciliation PR on `origin/main` (ADR-051,
`control-plane-replication-spec.md`, `chv-control-plane-replication-v1.md`,
E14 epic, amended ADR-011/030/034, runbooks, status/index links) — these are
currently absent from `origin/main` despite being referenced by the issue.
Then proceed in dependency order: (1) config/gate + cluster identity/epoch/
instance id + agent trust enforcement + `adopt --new-instance`, (2) local
verified snapshots/bundles/key hierarchy, (3) passive receiver/durable ack/
retention/status, (4) continuous checkpoint-safe stream + gap handling,
(5) optional S3 with separate state/alerts, (6) fenced restore/promotion +
trust update/split-brain tests, (7) BFF/CLI/metrics/UI status, (8)
qualification evidence. High-risk data-protection rules apply; no feature
claim until E13 evidence passes.

**C6. E03 (#865), #480, #1059, #186.** E03 remains environment-deferred
until real VLAN/uplink isolation lanes exist. #480 remains the umbrella
scenario tracker; rerun expanded nested-lab lanes after C1–C4. #1059 requires
a bare-metal runner/power-control facility and remains a disclosed
qualification gap unless maintainers elevate it to a gate. #186 awaits
maintainer rulings and a vSphere fixture source.

### 4.4 Track P — post-stable hardening and maintenance

- **#974** (data-protection): after stable promotion (and with #1080's
  `DeleteVolume` available on `main`), finalize the product decision and
  implement safe reclamation. Required regressions: late failure after
  storage open, second pending attached volume survives, any lease vetoes,
  delete-first ordering, idempotent replay, materialised volume keeps #792
  retention, and artifact cleanup proof before tombstone. Do not blindly
  delete `volume_kind IS NULL` rows or reverse #792.
- **#1024** (dependency contract): separate post-stable PR with explicit
  numeric-resolution decision, contract/test/fixture audit, BFF parse-error
  rendering, and removal of the Dependabot ignore rule. Not release-blocking.
- **#1028** (dedicated `chv-stord` user): high-risk permission-contract
  change after stable; needs upgrade migration/rollback, cross-UID socket/
  config/volume/device tests, `.deb`/`.rpm` assertions, named hardware
  validator, clean-install/KVM requalification, and a new RC + Stage C window.
  Do not bundle with stable-prep.
- **#1051** (refactor): schedule coordinated splits without behavior change
  — test-module extraction/`cellhv-core-store` modularization first, then
  `orchestrator`/`agent_server` after or alongside settled retirement slices
  to limit conflicts; one PR per file with workspace gates.
- **#186**: keep backlog until rulings/fixture environment.

## 5. Milestones and target windows

Dates are planning guidance, not release commitments; Stage C dates are fixed
by the recorded window.

| Milestone | Target window | Entry | Exit/evidence |
|---|---|---|---|
| M0 — Release operations | 2026-12-18 → 2027-01-08 (earliest); 2027-01-17 preferred | rc.23 published; exact-tag lanes passed; clean install opened Stage C | Day-2+ Stage C records; zero blocker-class defects; second-custodian key recovery recorded; no stable tag before exit checklist. |
| M1 — Immediate main safety/truth | Before/parallel with M0, first PRs | Plan merged; baseline green | L1 CP admission-without-dispatch fix; E14 docs reconciliation PR; issue metadata corrections (#866/#869/#871/#893/#875/#1112/#1059). |
| M2 — Legacy retirement core slices | Jan–Feb 2027 | M1 | L2 row 10 copy lane; L3 row 8/9 dispositions; L4 row 4 generation exposure with tests/checklist updates; #1050 remains open until all exit criteria. |
| M3 — WebUI UX foundation + operational | Jan–Feb 2027, parallel | UX-A issues ready | #1118/#1119/#1120/#1121/#1122/#1123 merged; then #1124/#1125/#1126/#1127/#1128 with evidence; UX-C follows. |
| M4 — Cluster E07/E08/E04/E14 first slices | Jan–Mar 2027, parallel where disjoint | #1099 on main; lab availability | E07 portable/lease evidence; E08 branch PR + #893 blockers closed; E04 residual scope defined/tested; E14 docs + first prerequisite slice; E09 core migration design/Rows 5–6. |
| M5 — Stable promotion or successor path | After Stage C exit (earliest 2027-01-08) | M0 exit checklist complete | Stable `v0.4.0` published with docs-only stable-prep, support matrix, evidence links, key recovery; otherwise classified successor RC with window restart; never move rc.23 tag. |
| M6 — Post-stable hardening | After M5 | Stable published | #974 safe reclaim decision/implementation; #1024 deliberate parser migration; #1028 isolation track with validator/migration; #1059 bare-metal/reboot if resourced; #186 ruled/deferred. |

## 6. Immediate priority queue (next actionable items)

1. **Operate rc.23 Stage C window** per R1; record day-2+ evidence on
   schedule and track blockers. Arrange/record second-custodian key recovery
   (R2). Do not tag stable or modify rc.23.
2. **Merge this plan and issue-metadata corrections** (docs-only) so the
   backlog reflects current `origin/main` truth.
3. **L1: fix CP admission-without-dispatch gaps** for `AddDisk`,
   `RemoveDevice`, `AddNet`, `ResizeDisk`, `SendGratuitousArp` (fail-closed
   pre-journal or justified dispatch), with tests and retirement-doc update.
4. **E14 Step 0: land ADR-051/spec/contract/runbook reconciliation** from
   `origin/main` so #1112 has real reviewed contracts; do not implement code
   against missing docs or unmerged local commits.
5. **UX-A foundations:** dispatch the independent P1 issues #1118, #1119,
   #1120, #1121, #1122, #1123 with focused scopes and review loops.
6. **C1/C2 E07/E08:** integrate #1099 portable export registry into E08
   branch, close #893 blockers with tests, and update #869/#893 evidence
   status.
7. **L2 row 10:** move core-managed copy dispatch/replay/observation to
   Core-native operation projection/status; remove legacy copy lane after
   compatibility confirmation.
8. **L4 row 4:** add supported VM `desired_generation` read/exposure and
   decide broader restore cases/dispositions.
9. **C3/C4 issue hygiene + design:** update #866/#871; write Core
   migration/re-homing design for rows 5–6/E09 and align E10; update E13
   dependency metadata for E14.
10. **Post-stable intake:** keep #974/#1024/#1028 deferred; confirm #1059
    gate status; preserve #186/#1051 queue placement.

## 7. Decisions required (maintainer rulings)

1. **#1112/E14 design docs:** approve landing the reconciled ADR-051/spec/
   contract/runbook set on `origin/main` before implementation, and confirm
   E14 scope order (identity/trust prerequisite first).
2. **Non-local storage classes:** for rows 1/3/16, decide Core implementation
   versus explicit unsupported disposition; coordinate with E07/E08/E09.
3. **#974 product policy:** delete row/tombstone vs retain tombstone for
   never-materialised boot volumes, while preserving #792 retention and
   artifact-proof requirements.
4. **#1059 gate status:** confirm whether bare-metal/host-reboot stays a
   disclosed post-v0.4.0 production-hardening gap or becomes a promotion
   gate requiring hardware/protocol change.
5. **#1028 validator:** name hardware validator/owner before option A work;
   confirm it starts only after stable and requires a new qualification
   window.
6. **#1059/#186 resources:** decide whether to fund bare-metal runner/power
   control and whether to adopt/defer VMware assessment with naming/fixture
   rulings.
7. **UX qualification:** identify operators for UX16 human sessions; if not
   available, keep usability qualification explicitly pending rather than
   inferring it from UI tests.

## 8. Validation and discipline for all implementation slices

- Start from a bounded scope on `origin/main`; use targeted validation first
  (`cargo check/test/clippy -p <package>`, focused UI tests/Playwright) then
  the repository gate before merge: `cargo fmt --all -- --check`,
  workspace build/clippy, full nextest, doctests, relevant packaging/docs/
  migration/etc checks. Use a short checkout path if process tests embed cwd
  into Unix socket paths.
- Preserve qualification tiers exactly ([QUALIFIED — KVM-VERIFIED],
  [CI-VERIFIED], [CONTAINER-VERIFIED], [CODE-SUPPORTED, UNQUALIFIED],
  [DESIGN-ONLY], [UNSUPPORTED/ABSENT]); lab/CI/nested-KVM/container evidence
  is never transferred or promoted by prose. Do not call rc.23 qualified
  before its window completes.
- High-risk changes (data-loss paths, isolation/sandboxing, mTLS/authz,
  lifecycle authority, migrations, privilege grants) require the
  CONTRIBUTING.md PR disclosure and linked verification evidence; include
  explicit rollback/forward-only caveats.
- Keep product work on `main`; only classified blocker-class or
  lane-only/docs backports go to `release/0.4` with an explicit
  `Window restart` decision. Never move immutable tags/assets or rewrite
  published release artifacts.
- For direct same-account PR merges, use the documented temporary
  ruleset-enforcement cycle with backup/restore verification; do not leave
  protection disabled.
- Review implementation slices iteratively to no findings; update issue/
  retirement docs with linked commit, tests, and evidence in the same slice.

## 9. Explicit non-goals of this plan

This plan does not close #1050, delete legacy handlers/reconcilers/adapters/
copy lane, remove `apply_network_policy`, collapse `AgentAuthorityMode`,
un-fence backup/HA/migration, change release-branch code, tag stable
`v0.4.0`, move rc.23 tags/assets, claim KVM/lab/release qualification from
disposition tests, implement E14 against missing docs, or alter
#974/#1024/#1028 post-stable decisions. It is an audit and sequencing
artifact grounded in the evidence available on 2026-12-18.
