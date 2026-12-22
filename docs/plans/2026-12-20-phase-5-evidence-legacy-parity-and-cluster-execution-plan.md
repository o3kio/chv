# Phase 5 — Evidence closure, legacy parity, portable storage, and cluster execution

**Status:** execution plan (2026-12-20), recorded before implementation.
**Predecessors:** the open-issue audit in
[`2026-12-18-open-issues-audit-and-next-phase-plan.md`](2026-12-18-open-issues-audit-and-next-phase-plan.md),
[`2026-12-18-phase-3-next-phase-execution-plan.md`](2026-12-18-phase-3-next-phase-execution-plan.md),
and [`2026-12-19-phase-4-ux-operational-and-lab-execution-plan.md`](2026-12-19-phase-4-ux-operational-and-lab-execution-plan.md).
**Baseline:** `origin/main` at
`deb442eca48dc2b8806e56587a1cf75257a186aa`
(`docs(evidence): record Phase 4 isolated nested-lab entry smoke`), with
**21 open issues** and **no open pull requests** at audit time. Release facts
remain the 2026-12-18 `docs/release/status.yaml` snapshot.

This is a planning artifact. It does not change product/runtime code, the
`release/0.4` branch, tags, assets, release status, or qualification claims.
Product work stays on `main` unless a change is explicitly classified as a
blocker/docs backport with a `Window restart` decision. Lab evidence remains
lab-only nested-KVM evidence, not release or bare-metal qualification.

## 1. Executive assessment

1. **Release remains time-gated, not code-blocked.** `v0.4.0-rc.23` is the
   only Stage C candidate and is **unqualified**. Its exact-tag real-KVM 6/6
   (`50303508733`) and fresh-host 4/4 (`50313279730`) lanes passed, and a clean
   install opened the 21–30 day Stage C window at `2026-12-18T15:00:19Z`
   (day 1 recorded). The window is open; earliest possible close is
   `2027-01-08` (30-day target `2027-01-17`). No open issue is a newly
   identified rc.23 blocker. Post-rc.23 `main` work is not in rc.23, and stable
   `v0.4.0` also requires zero blocker-class defects and the second-custodian
   key-recovery gate.
2. **WebUI implementation is complete enough to test, but qualification
   evidence is not.** All 16 #1117 children have merged implementations through
   PRs #1138–#1158; 14 are closed. **#1123** (UX15) and **#1133** (UX16) remain
   open only for outstanding evidence: implementation/evidence merged
   (`b0cacd74`/`#1143`, `c290e168`/`#1157`), UX16 records 12/12 automated
   journeys, 42/42 verified screenshots, and a documented baseline attempt, but
   **manual keyboard/screen-reader verification is PENDING — NOT RUN**, the
   **human usability study is PENDING — NOT RUN (0 participants)**, and 3 Axe
   incomplete items need manual review. Color contrast is owned by UX02/#1119
   and is not qualified by UX16. Automated route-click tests are mocked,
   client-side-role evidence; they are not production proof, server-side
   authorization proof, or human usability measurements.
3. **Legacy retirement (#1050) remains OPEN/NO-GO and is still the top
   P1/pre-production main-branch track.** Rows 2/7/17 are closed and locally
   qualified slices for rows 1/3/4/16 are on `main`. Phase 3 closed the
   P3-L1 admission-without-dispatch gap for `AddDisk`/`RemoveDevice`/`AddNet`/
   `ResizeDisk`/`SendGratuitousArp`, and row 9 pause/resume is Core-routed;
   #1134 audited the 42 row 8/9 surfaces. Remaining blockers include:
   non-local/qcow2/attached classes in rows 1/3/16; broader restore cases and
   missing supported VM `desired_generation` read exposure in row 4; Core
   migration/re-homing and drain semantics in rows 5–6; row 8/9 effectors that
   still need implemented Core paths or intentional unsupported dispositions;
   row 10's legacy copy replay/supervision lane; and row 15's release/removal
   gate. P3-L1 also recorded an **adjacent CP node-control truth gap**:
   `PauseNodeScheduling`, `ResumeNodeScheduling`, `DrainNode`,
   `EnterMaintenance`, and `ExitMaintenance` accept node operations with null
   dispatch-node resolution that later fail `DISPATCH_FAILED` even though the
   synchronous CP mutation succeeded.
4. **Cluster storage/migration has concrete implementation and evidence
   work.** E07's interim `nfs` class and three-host lane exist; the #1099
   portable export registry/resolver is on `main` after rc.23, but the
   cross-host/different-mount-path runtime lane, lease-acquire race/cross-host
   attach evidence, nonzero-`fsid` identity lane, and 5-node lane are unrun.
   E08's offline copy substrate remains on unmerged
   `feat/e08-volume-migration` (`c53d4a02`) and is blocked by #893's three
   recovery/locator blockers. E04 is partial: stopped-volume snapshot/clone
   ran in lab; running-VM `SnapshotVm`, agent-restart mid-copy, cross-node
   denial, and 5-node remain unexercised. E09's lab lane proved the legacy
   shared-storage state machine, but both agents ran `authority_mode=legacy`;
   core-managed `migrate_vm`/`cancel_migration` remain unimplemented and CP
   core migration/re-homing/drain does not exist. The legacy lane does not
   qualify core-managed migration.
5. **E14 design docs have landed, but implementation is still dependency-gated.**
   Phase 3 landed ADR-051, the replication spec/contract, E14 epic, and
   runbook/index reconciliation (`16c52d30`). The E14 epic requires E09
   shared-storage live migration to pass M4 before E14 starts and E11's
   key-separation/contract boundary first; no E14 code or qualification is
   claimed. E03 remains environment-deferred pending real VLAN/uplink
   isolation lanes; E10 and E11 stay blocked behind E09/E07 and E04/E07/E11
   criteria respectively; E13 remains the terminal qualification gate.
6. **Post-stable and maintenance items stay deliberately separated.** #974
   (safe boot-row reclamation; #1080's `DeleteVolume` is now on `main` but the
   product policy and artifact-absence proof are unresolved), #1024
   (`serde-saphyr` 3.x), and #1028 (dedicated `chv-stord` user; requires a
   named hardware validator and a fresh RC/Stage C window) remain deferred past
   stable. #1059 (bare-metal KVM/reboot/power-cut) is hardware and gate-status
   dependent. #1051 (oversized-module splits) needs conflict-aware scheduling.
   #186 remains backlog pending product rulings and a fixture source.
7. **Phase 5 therefore has five parallel tracks:** **R** release operations
   (time-gated), **U** WebUI manual/human qualification closure, **L** legacy
   parity/copy/migration slices (#1050), **C** portable storage/E08/E04/E09
   and gated epics, and **P** conditional post-stable/maintenance work. Safety
   and truth fixes plus evidence closure come before deletion or new
   capability claims.

## 2. Scope of this phase

| Slice | Track | Issues | Gate / disposition | Primary area |
|---|---|---|---|---|
| P5-R1 | R | rc.23 Stage C | Active now; no code | Stage C day-2+ evidence, blocker tracking |
| P5-R2 | R | stable promotion | After window exits | Support matrix/key recovery/stable-prep docs only |
| P5-U1 | U | #1123, #1133 | Manual evidence pending | Manual keyboard/screen-reader/reflow verification and Axe review |
| P5-U2 | U | #1133, #1117 | Human study pending | Human usability sessions/evidence and epic disposition |
| P5-L1 | L | #1050 adjacent finding | Immediate safety/truth slice | CP node-control accepted-operation dispatch gap |
| P5-L2 | L | #1050 row 10 | Main parity slice | Core-native copy dispatch/replay/observation; legacy copy lane |
| P5-L3 | L | #1050 rows 8/9 | Ruling-dependent | Per-surface #1134 dispositions/implementations/removals |
| P5-L4 | L | #1050 row 4 | Main parity slice | VM `desired_generation` exposure and restore boundary |
| P5-L5 | L | #1050 rows 1/3/16 | Ruling-dependent | Non-local/qcow2/attached storage class dispositions |
| P5-L6 | L/C | #1050 rows 5/6, #871 | Shared design/implementation | Core migration/re-homing and drain semantics |
| P5-L7 | L/R | #1050 row 15 | Release gate | Deprecation/migration guidance, rollback matrix, removal decision |
| P5-C1 | C | #869, #893 | Main cluster evidence slice | E07 portable identity, lease race, cross-host lane |
| P5-C2 | C | #870, #893 | Main cluster implementation slice | E08 rebase, portable locator, recovery blockers, lab lane |
| P5-C3 | C | #866 | Main cluster slice | E04 running-VM snapshot/restart/cross-node evidence |
| P5-C4 | C | #871, #480 | Design first, then implementation | E09 core-managed migration/re-homing and lab lane |
| P5-C5 | C | #1112 | Gated on E09 M4 + E11 key separation | E14 gate review; conditional first prerequisite slice |
| P5-C6 | C | #865, #872, #873, #875, #480 | Blocked/deferred/prep | E03/E10/E11/E13 metadata, gating, and lane ownership |
| P5-P1 | P | #974 | Conditional post-stable | Safe never-materialised boot-volume reclamation |
| P5-P2 | P | #1024 | Conditional post-stable | Deliberate `serde-saphyr` 3.x migration |
| P5-P3 | P | #1028 | Conditional post-stable | Dedicated `chv-stord` user permission contract |
| P5-P4 | P | #1059 | Decision/hardware-dependent | Bare-metal KVM and reboot/power-cut qualification |
| P5-P5 | P | #1051 | Opportunistic/low-conflict | Pure module splits without behavior change |
| P5-P6 | P | #186 | Backlog | VMware assessment/import design backlog |

### Explicitly out of scope in this phase

- Closing #1050 or deleting legacy handlers/reconcilers/adapters/copy lane,
  removing `apply_network_policy`, or collapsing `AgentAuthorityMode` without
  all seven exit criteria and reviewed evidence.
- Claiming E07/E08/E09/E11/E13/E14 qualification from unit, mocked, container,
  or legacy-mode lab evidence.
- Starting E14 implementation before its E09/M4 and E11 prerequisites are
  satisfied, or starting E10/E11 code before their dependencies.
- Implementing E03 without real/emulated VLAN trunk/uplink isolation lanes;
  half-built network isolation is rejected.
- Any `release/0.4` product change, successor RC, stable tag, rc.23 tag/asset
  move, or stable-prep code change. Only classified blocker/docs changes are
  eligible for `release/0.4` with an explicit window-restart decision.
- Landing #974/#1024/#1028 in stable-prep, implementing #1028 before stable or
  without a named hardware validator, or claiming #1059 bare-metal evidence
  without a real runner/power-cut lane.
- Modifying host rc.23 services/config, replacing host packages, or moving
  rc.23 evidence/assets. Lab work stays isolated under `/tmp/opencode/lab`.

## 3. Open-issue audit (21 issues)

Statuses are verified against live GitHub issue bodies/comments and the
`origin/main` baseline above. A recommendation is not a closure claim.

| Issue | Labels / priority | Verified state at baseline | Phase 5 disposition / closure gate |
|---|---|---|---|
| #186 | enhancement | VMware assessment/import design proposal only; no code; awaiting product rulings on adoption/defer, naming, live vCenter scope, and fixture source. | Keep backlog. No implementation unless rulings and a vSphere fixture are provided; not a release/cluster dependency. |
| #480 | enhancement, p2, testing | Phase-4 isolated nested-lab entry smoke merged (`deb442ec`/`#1158`): 3 nodes SSH/nested KVM, enrollment `core-managed`, node1 create/boot/stop/start/stop/delete, host rc.23 isolation. Fabric, storage-migration, snapshot-clone, live-migration, failure/scale matrix remain out of lane. | Keep umbrella open. Run targeted expanded lanes as C1–C4 land and record each row/gap; E13 owns formal failure matrix. Close only when all scenario rows have linked evidence. |
| #865 | p2, pre-production | E03 VLAN networking explicitly deferred; no realization code; needs 3/5-node VLAN trunk/uplink, MTU/refusal and wrong-bridge isolation lanes. | Stay deferred unless real/emulated VLAN/uplink isolation environment is funded and documented. Do not half-build security-sensitive networking. |
| #866 | p2, pre-production | Stopped-volume `SnapshotVolume`/`CloneVolume` core-managed paths and truthful CP status are merged/lab-exercised; post-cut row 3/4/17 work is on `main`, not rc.23. Running-VM `SnapshotVm`, agent restart mid-copy, cross-node attach/denial and 5-node remain unrun; issue body lags current main. | Update issue body. Implement/verify P5-C3 running-VM snapshot pause/resume, restart recovery, cross-node denial/no second writer, and lab lane; 5-node if available. Keep E11 gated on E04/E07. |
| #869 | p1, pre-production | Interim `nfs` class + three-host nested-KVM lane exist; #1099 portable export registry/resolver is on `main` post-rc.23 but not rc.23; cross-host/different-mount-path runtime, nonzero `fsid`, lease-acquire race/cross-host attach, and 5-node lanes are unrun. | Top cluster priority with #893. P5-C1 integrates #1099 resolver, exercises lease race/expiry/self-pause and portable identity lanes, records evidence; keep interim/single-export and unqualified tiers until specific lanes pass. |
| #870 | p2, pre-production | E08 copy/verify/commit substrate exists on unmerged `origin/feat/e08-volume-migration` (`c53d4a02`); not PR-ready; blocked by #893 locator/recovery blockers. | P5-C2: rebase/port onto `main` with #1099 `export_ref` placement, close #893 blockers with tests, open PR, run 3-node local→NFS/start-on-node-b + kill-mid-copy/rollback lane. Close only when epic acceptance/evidence is met; 5-node capacity lane if available. |
| #871 | p1, pre-production | E09 lab lane proved shared-storage state machine on a two-node nested lab, **both agents legacy**; core-managed `migrate_vm`/`cancel_migration` fail closed unimplemented; CP core migration/re-homing absent; missing destination capacity/CPU-baseline/seed preflight, shared GARP and blackout measurement; `migration.live` fenced on legacy. | Shared with rows 5–6. P5-C4 does design/contract first, then Core migration admission/preflight and executor/CP orchestration/reaping/drain, then core-managed nested-lab lane. Keep #871 open until core-managed/refusal/blackout evidence; 3/5-node 100-migration/blackout SLO remains E09-qual/E13. |
| #872 | p2, pre-production | E10 not started; depends on E09 evacuation and E07 storage-class skew. | Blocked/deferred. Do not implement until E09 and E07 lanes are accepted; no capability claim. |
| #873 | p2, pre-production | E11 backup/restore hard-fenced (`501 NOT_IMPLEMENTED`); depends on E04 local primitives and E07 NFS/lease snapshot/clone/restore RPCs plus its own manifest/pause/restore-validation criteria; key separation/contract boundary needed for E14. | Keep fence and truthful operator disclosure. No un-fencing in Phase 5; only prerequisite contract/key-separation work if E14 gating requires and E04/E07 criteria are met. |
| #875 | p2, pre-production | E13 terminal hardening/scale/chaos/field qualification not started; body dependency list predates E14 superseding E12; existing lanes are single-host/nested/lab. | Update metadata to include E14 and E12 supersession. Define/reconcile qualification matrix/harness scope, but do not claim runs. Terminal gate only after epics and real 3/5-node/bare-metal conditions; no capability claim before evidence. |
| #893 | p2, pre-production | E08 follow-up blockers remain: no portable locator/`storage_pool_ref` swap (use #1099 `export_ref` placement), committed-final recovery after stord/CP restart, accept-crash lease re-acquisition; lower-priority path-redaction/typed-error/operation-id-poll/accept-time guard items remain. #1099 is on `main`; issue wording partially stale. | Make P5-C2 complete all three blockers with tests and explicit packaging/authority behavior; address lower-priority items; update issue wording. Close when merged PR/tests prove closure; do not close by prose. |
| #974 | bug, p2, data-protection | #1015 release half fixed (#1015/PR #1022): failed core-managed create releases never-materialised boot volume at fresh generation, no artifact; remaining orphan `Detached` row has no product delete path on core-managed. #1080 Core `DeleteVolume` is on `main` (not rc.23). #792 materialised retain rule untouched. Product delete-row/tombstone decision still required; #1031 was rejected for unsafe predicate. | Conditional post-stable P5-P1. First obtain product decision, persist exact boot-volume identity in create transaction, prove artifact absence/cleanup through journaled `DeleteVolume` (never blind row delete), ensure lease veto/delete-first/idempotent/partial-materialisation regressions and #792 retention. Not a v0.4.0 blocker. |
| #1024 | p2, dependencies | `serde-saphyr` 3.x migration deliberately deferred past v0.4.0; Dependabot 3.x ignore rule added in #1025; numeric-resolution contract and consumer/fixture audit pending. | Conditional post-stable P5-P2 as a separate PR: decide >`u64::MAX` numeric contract, adapt parser options/consumers/fixtures/UI YAML, update YAML contract/tests/BFF parse errors, remove ignore rule. Not release-blocking. |
| #1028 | p2, security, pre-production | Option B (`User=chv` + systemd sandbox) is shipped for v0.4.0; option A dedicated `chv-stord` user requires socket/volume/config migration, cross-UID access tests, package smoke assertions, named hardware validator, and a new RC/fresh Stage C window. | Conditional post-stable P5-P3 only after stable and a named owner/hardware validator exist. Do not bundle with stable-prep; require migration/rollback, tests, requalification and high-risk disclosure. No qualification claim on filing. |
| #1050 | enhancement, p1, pre-production | **OPEN/NO-GO.** ADR-050/checklist and fence landed; rows 2/7/17 closed; rows 1/3/4/16 local-qualified slices on `main`; P3-L1 admission fail-closed and pause/resume Core-routed; #1134 42-surface row 8/9 audit merged. Remaining rows: 1 non-local, 3 non-local/qcow2/attached, 4 broader/UI generation, 5, 6, 8, 9 remaining effectors, 10 copy lane, 15 release/removal gate. Adjacent CP node-control dispatch truth gap open. | Top main track. Execute P5-L1/L2/L4 and ruling-gated P5-L3/L5/L6; maintain checklist with linked code/test evidence. #1050 closes only when all seven mode-matrix exit criteria are met; no legacy removal/qualification claim from planning or dispositions. |
| #1051 | p2 | Oversized production modules remain (`orchestrator`, `agent_server`, `process`, `reconcile`, `cellhv-core-store`, `cmd/chv-agent main`); no behavior change requested. | Opportunistic P5-P5 only in files not actively conflicted by L2/L3/C4; start with inline-test extraction / core-store modularization; one PR per file, public API unchanged, full gates. Not a release blocker. |
| #1059 | p2, testing, pre-production | No bare-metal KVM, clean host reboot with running VMs, or unclean power-cut evidence; support matrix discloses non-claims. Issue says single-host gap blocks stable production claim; current v0.4.0 path treats it as disclosed non-claim. | Maintainer ruling required (promotion gate vs post-v0.4.0 production-hardening gap). P5-P4 records ruling; only with a funded bare-metal runner and power-control facility add reboot/power-cut legs and BAREMETAL tier evidence, update §7/§9. Never fabricate a runner or claim. |
| #1112 | p2, security, data-protection, pre-production | E14 active-passive CP replication design-only; Phase 3 landed ADR-051/spec/contract/epic/runbook reconciliation (`16c52d30`). No implementation/qualification. Epic gates: E09 M4 before E14 starts; E11 key-separation/contract boundary first; E01/E02/E06 transport/lifecycle/observability prerequisites. | P5-C5 is a gate review only. Keep gated until prerequisites pass; if cleared, start prerequisite identity/epoch/instance/trust + `adopt --new-instance`, then snapshot/bundle/key hierarchy, receiver/durable ack, stream, optional S3, fenced restore/promotion, BFF/CLI/metrics/UI, evidence in epic order. High-risk data-protection; no claim before E13. |
| #1117 | enhancement (epic) | All 16 child implementations merged (#1138–#1158); 14 children closed; #1123/#1133 remain open only for manual/human evidence; epic status comment explicitly records no human/release qualification. | Keep open until #1123/#1133 acceptance evidence is recorded or maintainer explicitly records it outstanding (P5-U1/U2). Do not close by prose or from mocked tests. |
| #1123 | enhancement, p1 | UX15 implementation merged (`b0cacd74`/`#1143`): accessible dialog/backdrop separation, focus trap/restore/Escape, nav/menu semantics, responsive drawer/inspector, shortcuts, unique IDs, light/dark Axe/reflow automation (505 unit tests, UX15 E2E 19/19). Manual screen-reader (NVDA/JAWS/VoiceOver/Orca) and manual keyboard/reflow evidence PENDING — NOT RUN. | P5-U1 manual verification against tested commit, representative dialogs/wizard/confirmation/task detail/mobile drawer in both themes and supported widths/200% zoom; fix defects found; document remaining exceptions individually. Close only after manual evidence (or explicit maintainer decision outstanding). |
| #1133 | enhancement, p2, testing | UX16 implementation/evidence merged (`c290e168`/`#1157`): deterministic 120-instance fixtures, 12 journeys, reproducible runner, 42/42 verified screenshots, 22/0/0/1 checklist, baseline attempt 0/12 with 36 blockers, redaction fix; report records human study PENDING (0 participants), manual keyboard/screen-reader PENDING, 3 Axe incomplete items, color contrast not qualified. | P5-U1/U2: manual a11y/reflow + Axe incomplete review, recruit ≥3 novice infra users + 2 experienced operators where available, record real results/sample limits/failures/unresolved findings; fix issues found; keep pending/explicit outstanding if not run. Close only per acceptance criteria or explicit maintainer decision; no fabricated timings/improvement claims. |

## 4. Work package definitions and acceptance criteria

Each issue body remains authoritative for detailed acceptance criteria. Slices
use one worktree/branch per slice from `origin/main`, independent review loops
to `NO FINDINGS`, fresh green CI, and high-risk disclosure under
`CONTRIBUTING.md` where applicable.

### 4.1 Track R — release and qualification operations (time-gated, no code)

**P5-R1 — Operate the rc.23 Stage C window.**

- Keep the clean-installed rc.23 host on the published artifact; record
  day-2+ evidence on a regular schedule in the qualification evidence area
  with real observations only. Do not backfill/fabricate days.
- Track blocker-class defects. Any blocker-class defect requires a classified
  successor RC on `release/0.4` (or classified docs/lane-only change) with an
  explicit `Window restart` decision; never move rc.23 tags/assets or transfer
  evidence.
- Day-2+ checks cover lifecycle create/start/stop/restart/delete,
  desired/observed convergence, restart/recovery, resource-leak/drift, and
  disclosed day-1 residuals. `releases/latest` remains stable `v0.3.0`; rc.23
  remains a pre-release.
- Completion: day-2+ records exist for the window duration; no false
  qualification. Earliest close 2027-01-08; preferred 2027-01-17.

**P5-R2 — Stable promotion prerequisites (after window exit).**

- After ≥21 days (30 preferred), record window completion with exact evidence
  set and zero unresolved blocker-class defects.
- Complete/record second-custodian key recovery for release key
  `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`; this is a promotion
  gate, not an rc.23 artifact edit.
- Keep stable-prep delta to allowed `docs/**` + `CHANGELOG.md`; no product code.
- Verify published release notes carry legacy deprecation/migration guidance
  for #1050 row 15 when v0.4.0 ships (prepared as docs/changelog content; do
  not rewrite rc.23 assets).
- Stable `v0.4.0` may be tagged only when exact-tag lanes pass on the candidate
  tag, artifact-specific support matrix exists, Stage C completed, zero
  blocker defects, second-custodian key recovery recorded, and final drift
  check passes. Otherwise publish a classified successor RC and restart the
  window.

### 4.2 Track U — WebUI evidence closure

**P5-U1 — Manual accessibility/reflow verification (#1123, #1133).**

- **Areas:** `docs/evidence/webui-ux/evidence.md` and evidence artifacts;
  fixes limited to components implicated by actual manual findings.
- **Required outcome:** run real manual keyboard-only and screen-reader checks
  (NVDA/JAWS/VoiceOver/Orca as available) and reflow screenshots on the tested
  commit for representative shell/palette/search/mobile drawer, wizard,
  confirmation, bulk dialog, task detail, and technical inspector in both
  themes at 1440/1280/1024/390px and 200% zoom (including 640 CSS px/2x
  equivalent where applicable). Manually review the 3 documented Axe
  incomplete items (dashboard 1440, task detail 1440, dashboard 640px
  zoom-equivalent); document each remaining exception individually. Re-check
  contrast evidence ownership under UX02/#1119; do not claim WCAG conformance
  from Axe alone.
- **Evidence:** named tested commit, commands, assistive-tech/OS/browser
  versions, observations, failures/limitations, and fixed defect PRs/tests.
  Update #1123/#1133 comments with real results; if not run, keep
  `PENDING — NOT RUN`.
- **Completion:** #1123 manual/keyboard/reflow acceptance evidence recorded
  with remaining exceptions documented, or explicit maintainer decision that
  it remains outstanding; no fabricated human/a11y claim.

**P5-U2 — Human usability study and #1117 disposition (#1133, #1117).**

- **Required outcome:** recruit at least 3 infrastructure users unfamiliar
  with CHV and 2 experienced operators where available, per #1133 protocol
  (`docs/evidence/webui-ux/evidence.md`). Record anonymized roles/experience,
  completion, actual timings, errors, routing/navigation observations,
  desired/observed/stale-state explanation, consequence/downtime/manual-drift
  interpretation, discoverability targets, participant sample limits, failures
  and unresolved findings. Do not invent participants, timings, or improvement
  claims.
- **Proof:** append actual results to the evidence report/raw result files;
  open/fix behavioral defects found through the campaign's normal review/CI
  flow; rerun automation only after changes.
- **Completion:** human evidence recorded and accepted, or explicit maintainer
  decision records human qualification as outstanding and keeps #1117/#1133
  truthful; epic closes only when child acceptance evidence is complete or
  explicitly recorded outstanding per #1133.

### 4.3 Track L — legacy authority retirement (#1050)

Keep #1050 OPEN/NO-GO until all seven mode-matrix exit criteria pass. Update
`docs/specs/ops/legacy-authority-retirement.md` and mode-matrix truth with
linked code/tests/evidence in each slice; do not delete legacy paths before
their row is dispositioned/removed and the removal gate permits.

**P5-L1 — CP node scheduling/maintenance operation truth gap.**

- **Problem:** P3-L1 documented that `PauseNodeScheduling`,
  `ResumeNodeScheduling`, `DrainNode`, `EnterMaintenance`, and
  `ExitMaintenance` synchronously mutate node state and journal/accept
  `resource_kind = node` operations, but claim SQL resolves dispatch nodes
  only from VM/volume/network rows. These rows get `node_id = NULL`, dispatch
  refuses/no-targets them, and retries mark them `Failed/DISPATCH_FAILED`
  even though the CP mutation succeeded.
- **Required outcome:** choose and implement a truthful operation model:
  either terminalize/represent these synchronous CP-only controls without
  async agent dispatch (truthful status/audit/operation row semantics), or
  give them a justified dispatch target if an agent action is actually
  required. Do not fabricate dispatch success or accept a row that cannot
  terminate truthfully. Preserve existing synchronous node-state behavior,
  audit, and legacy/core-managed semantics; add tests for all five controls
  and status/operation projections.
- **Proof:** targeted controlplane/store/BFF tests, full gates, retirement/
  issue note. No multi-host evacuation/PauseNodeScheduling capability claim.

**P5-L2 — Replace the supervised legacy copy lane (row 10).**

- **Areas:** `crates/chv-agent-core/src/legacy_copy_replay.rs`, CP
  `SupervisedLegacyCopy`/`[orchestrator.legacy_copy]`/metrics/capability,
  copy operation projection/observation in `chv-controlplane-service`,
  executor/core operation status, tests/docs.
- **Required outcome:** move copy-operation dispatch/replay/observation to
  Core-native operation projection/status using the existing copy send seam/
  timeout policy work (#959) where appropriate; remove or fence
  `legacy_copy_replay_v1` capability, legacy replay fence, CP lane, and
  metrics after compatibility is preserved. Keep wire/schema compatibility per
  ADR-014 and explicit legacy-node compatibility decision. Maintain existing
  snapshot/clone semantics, idempotency, cancellation, restart/replay, and
  truth of CP/Core operation terminal states.
- **Proof:** unit/integration tests proving core-managed snapshot/clone
  lifecycle without legacy lane, replay/restart/idempotency, capability/
  metrics behavior, and no accepted-without-execution truth gap. High-risk
  lifecycle/idempotency disclosure; full workspace gates. Update row 10 only
  if removal/compatibility criteria are proven; #1050 stays open.

**P5-L3 — Row 8/9 effector dispositions (#1050, #1134 table).**

- **Inputs:** the 42-surface executable table in
  `docs/specs/ops/legacy-authority-retirement.md` (16 fail-closed legacy-only
  RPCs, 20 Core-routed compatibility RPCs, 2 Core executor-only network
  commands, 4 carve-out/gate surfaces) and the caller/reachability notes.
- **Required outcome:** obtain maintainer approval for per-surface
  disposition: implement a Core operation/API where a supported workflow needs
  it (e.g. network lifecycle/`AttachNetwork`/`DetachNetwork` only if E03/E09
  needs it; `cancel_migration` and GARP with E09/row 5–6; other surfaces only
  with a justified supported caller), or record an intentional unsupported
  disposition and remove the caller/handler only after no supported deployment
  depends on it. Preserve the shared `apply_network_policy` carve-out and
  shared console/metrics/supervisor behavior; do not delete them blindly.
- **Proof:** for each changed surface, tests proving typed refusal/no side
  effects or Core execution/status, authority-mode behavior, no false
  capability/RPC claim, and checklist/table update. Legacy-only handlers remain
  until the removal gate permits. High-risk lifecycle/network disclosure if
  behavior changes.
- **Completion:** row 8/9 surfaces closed by linked code/test evidence or
  explicitly dispositioned in the removal plan, not by prose or blind
  deletion.

**P5-L4 — Row 4 VM generation exposure and restore boundary.**

- **Required outcome:** add a supported read-only way to obtain VM
  `desired_generation` (additive BFF/CLI/UI contract as appropriate) so a
  caller can supply the required positive matching `expected_generation` for
  Core-managed `RestoreSnapshot`; keep stale/missing/invalid generation
  fail-closed and preserve `expected_generation` fencing. Decide and document
  the boundary for broader snapshot-restore cases (snapshot
  integrity/memory/device/firmware compatibility, attached/running cases):
  implement qualified cases or record explicit unsupported disposition; keep
  row 4 narrow where unqualified.
- **Proof:** BFF/CLI/UI contract tests for generation read/exposure,
  authorization/redaction, Core restore accept/replay/refusal tests, and
  integration/UI tests for any newly supported surface. No KVM/integrity claim
  without evidence. Update row 4 truthfully.

**P5-L5 — Rows 1/3/16 non-local/qcow2/attached storage dispositions.**

- **Decision gate:** maintainer ruling required before code: implement
  backend-qualified Core create/restore/resize for non-local classes
  (`lvm`/`ceph`/`iscsi`/`nfs`), qcow2/unknown images, and attached cases, or
  record explicit unsupported dispositions and remove legacy
  handlers/callers once no supported deployment relies on them. Coordinate
  with E07/E08/E11 backend contracts and E08 portable `export_ref` placement.
- **Required outcome:** implement the approved option with fail-closed
  authority/provenance/generation/lease/attachment checks, typed errors,
  operation-scoped stord claims/cleanup where applicable; never claim
  all-class retirement from local slices or weaken #792 retention. Update
  checklist rows only with linked tests/evidence. High-risk storage/
  data-protection disclosure.

**P5-L6 — Rows 5/6 Core migration/re-homing and drain (shared with P5-C4).**

- **Required outcome:** design and implement CP-driven Core migration/
  re-homing and drain semantics with E09: operation model/journal,
  preflight/admission, standby/handoff/cutover/no-source-resume, cancel/reaper,
  failure/rollback/NeedsAttention, drain and evacuation truth, and explicit
  operator procedure where automatic re-home is unsupported. Keep
  `migration.live` fenced on legacy; do not infer automatic evacuation from
  synchronous node state or legacy behavior.
- **Proof:** design/contract update, Core/CP/store/agent tests for operations,
  failure/crash/restart, drain block/allow-stop semantics, and core-managed
  lab evidence via P5-C4. Rows 5/6 close only when implemented/dispositioned
  with tests and evidence.

**P5-L7 — Row 15 release/removal gate.**

- Track deprecation/migration guidance in CHANGELOG/published v0.4.0 release
  notes (P5-R2), compatibility/rollback matrix update only when legacy is no
  longer a rollback target, and maintainer removal decision/date/go-no-go
  evidence. Target remains 2027-06-30; no removal is claimed by this phase.
- **Completion:** #1050 exit criteria 5–7 have published/recorded evidence;
  otherwise #1050 stays OPEN/NO-GO.

### 4.4 Track C — cluster-1.0 epics

**P5-C1 — E07 portable export identity, lease race, and cross-host evidence (#869, #893).**

- **Areas:** `crates/chv-stord-core`, `crates/chv-agent-core` lease/attach/
  detach paths, `crates/chv-controlplane-service/src/storage_exports.rs`/
  placement/orchestrator, evidence `docs/evidence/cluster-1.0/E07-nfs-class.md`.
- **Required outcome:** integrate the merged #1099 portable export registry/
  resolver into attach/detach/placement/cleanup; prove canonical
  `(server, export_path)` identity and explicit dataset/fsid lineage boundary
  (zero-fsid lab export limitation disclosed); exercise cross-host/different
  mount-path and nonzero-`fsid` lanes; verify lease-acquire race/exactly-one-
  winner across hosts, expiry-not-authority, active-I/O expiry pause/stop/
  `write_unfenced`, and operator reconciliation paths; align refusal/error
  names and docs drift found in the ledger. Run 3-host lane and 5-node lane
  when capacity exists; record exactly what ran.
- **Proof:** unit/integration tests for resolver/attach/detach/placement and
  witness/locator identity; nested-KVM lab lane evidence with commands/raw
  results. Keep `nfs` interim/single-export and `[CODE-SUPPORTED, UNQUALIFIED]`
  until specific lanes pass; no production claim.

**P5-C2 — E08 offline volume migration and #893 recovery (#870, #893).**

- **Areas:** `feat/e08-volume-migration` branch files (controlplane
  volume-migration operation/store/API, stord copy/commit, BFF/CLI/UI status),
  #1099 export/placement contract, migrations numbering against current main,
  evidence `docs/evidence/cluster-1.0/E08-volume-migration.md`.
- **Required outcome:** rebase/port the unmerged branch onto current
  `origin/main`; replace the locator swap with #1099 `export_ref`/portable
  placement so the volume can start on node-b; add committed-final recovery
  after stord/CP restart (adopt/verify journaled digest or guarded
  final-discard for pre-swap rows); add accept-crash lease re-acquisition in
  start/advance; address lower-priority items (path redaction, typed error
  mapping, operation-id polling, accept-time StartVm guard); add crash/
  restart/idempotency tests and open a reviewed PR only after blockers close.
- **Proof:** branch tests incl. kill-mid-copy/rollback/checksum mismatch/
  orphan cleanup, then 3-node nested-lab lane: stopped VM local→NFS,
  verify/checksum, start on node-b with lease, rollback/source retention;
  5-node capacity pressure concurrent-copy lane if available. No online/
  zero-downtime claim. High-risk data-path disclosure; no capability claim
  before lane.

**P5-C3 — E04 residual running-VM snapshot/restart/cross-node (#866).**

- **Required outcome:** update #866 to current main; verify/harden Core-managed
  running-VM `SnapshotVm` pause→snapshot→resume semantics (crash-consistent,
  no second writer, typed refusals), agent restart mid-copy and restart/
  `OPERATION_IN_DOUBT`/recovery behavior, cross-node attach/denial and
  5-node/no-second-writer checks; preserve stopped-volume
  `SnapshotVolume`/`CloneVolume` and truthful CP/Core status. Keep E11 gated
  on E04/E07.
- **Proof:** unit/integration tests for journal/restart/copy ordering/
  capability checks, 3-node nested-lab lane with boot/artifact integrity,
  explicit gaps for 5-node if capacity unavailable. Update E04 evidence and
  issue only with actual results; no qualification claim.

**P5-C4 — E09 core-managed live migration and CP re-homing/drain (#871, #1050 rows 5/6).**

Split into gated sub-slices; do not start P5-C4B before P5-C4A design/
contract is reviewed and merged.

- **P5-C4A — Design/contract and Core admission/preflight.** Define the
  core-managed migration/re-homing command and journal operation model,
  migration intent/handoff/standby/cutover/activation/cancel/reaper semantics,
  generation/authority fences, drain/re-home semantics, legacy fence, and
  contract refusal registry (including destination capacity, CPU baseline,
  seed/local, network isolation/GARP/blackout measurement). Implement the
  first reviewed slice: Core-managed admission/preflight/submit surface with
  fail-closed unsupported/refusal behavior and no accepted-without-dispatch
  rows; update specs/ADRs/contracts and retirement rows 5/6 status honestly.
- **P5-C4B — Core executor/CP orchestration/recovery.** Implement the Core
  migration operation/state machine, CP orchestration/reaper/cancel/drain/
  re-home paths, destination standby/export identity/tap pre-create/GARP,
  no-source-resume after send, forward recovery/NeedsAttention, and
  cross-node lease/placement commit. Add unit/integration/crash/restart/
  failure-injection tests. Keep `migration.live` fenced on legacy; no
  automatic evacuation claim until Core drain semantics exist.
- **P5-C4C — Core-managed nested-lab lane.** Build a core-managed 2-node
  shared-NFS/migration-tunnel lane (and 3-node if E03/network prerequisites
  are met) using #1099 portable export identity and CP migration config;
  prove preflight refusal matrix, cutover/handoff/epoch advance, guest boot
  id/canary continuity, no source resume including CP/agent crash, GARP, and
  measured blackout where available. Record failures/gaps; 3/5-node,
  100-migration runs, blackout SLO, split-VM injection at scale remain
  E09-qual/E13-owned and unclaimed until run.
- **Proof:** design/contract review, tests, lab evidence; update #871 and
  retirement rows 5/6 only with linked code/tests/evidence. High-risk
  lifecycle/multi-host/isolation disclosure.

**P5-C5 — E14 control-plane replication gate review (#1112).**

- **Required outcome:** verify and record the E14 dependency gate: E09 M4
  live-migration acceptance and E11 key-separation/contract boundary (plus
  E01/E02/E06 prerequisites) must land before E14 implementation starts per
  the epic. If not satisfied, do not start code; update #1112/status note with
  the exact remaining gate.
- If gates are cleared during Phase 5, the first reviewed slice is only the
  epic's prerequisite work: `[control_plane_replication]` config/gate,
  `cluster_identity`/`cluster_epoch`/`cp_instance_id`, agent trust
  enforcement, offline pinned operator trust key + signed trust-update/ack,
  and `chv-controlplane adopt --new-instance` fenced restore/promotion. Later
  order remains snapshots/bundles/key hierarchy → passive receiver/durable
  ack/retention → continuous stream/gap fail-closed → optional S3/RustFS →
  fenced restore/promotion/runbook → BFF/CLI/metrics/UI → evidence/E13.
- **Proof:** gate record; if implemented, unit/integration/crash/split-brain
  tests and high-risk data-protection disclosure. No replication/failover/DR
  capability claim before E13 qualification evidence.

**P5-C6 — E03/E10/E11/E13 and #480 coordination.**

- **#865 E03:** remain deferred unless a real/emulated VLAN trunk/uplink
  isolation environment and lane are available; do not implement partial
  isolation. Record environment gap truthfully.
- **#872 E10:** remain blocked on E09 evacuation and E07 storage-class skew;
  no implementation claim.
- **#873 E11:** keep `501 NOT_IMPLEMENTED` fence; only prerequisite key-
  separation/contract work if needed for E14 and E04/E07 gates are met; do not
  un-fence routes until E11 criteria pass.
- **#875 E13:** update dependency metadata to include E14 and note E12
  supersession; reconcile scenario/qualification matrix and harness scope,
  but do not claim scale/chaos/field runs. Terminal gate remains after epics
  and real 3/5-node/bare-metal conditions.
- **#480:** after each merged lane (C1/C2/C3/C4), run the bounded expanded
  nested-lab scenario rows that are actually supported and record exact
  pass/fail/gaps in evidence/issue. Keep #480 open with explicit remaining
  rows; E13 owns the formal failure matrix. No full-stack qualification claim
  from the Phase 4 entry smoke or a single lane.

### 4.5 Track P — conditional post-stable and maintenance

Do not start these in stable-prep or before stable `v0.4.0` unless maintainers
explicitly change the rule and record a new release/qualification plan.

**P5-P1 — #974 safe never-materialised boot-volume reclamation.**

- Obtain product decision (delete row/tombstone vs retain tombstone) while
  keeping #792 retention for materialised volumes. Use #1080's Core
  `DeleteVolume` lifecycle; persist exact boot-volume identity (volume id /
  creating operation or generation, `device_name='vda'` defense-in-depth) in
  the create transaction; require positive artifact-absence/cleanup proof and
  journaled deletion, not blind row deletion. Regressions: late failure after
  storage open, second pending attached volume survives, any lease vetoes,
  delete-first ordering converges, idempotent replay, materialised volume
  retains #792, partial materialisation converges. High-risk data-protection
  disclosure; no KVM/lab claim beyond actual evidence.

**P5-P2 — #1024 deliberate `serde-saphyr` 3.x migration.**

- Separate post-stable PR: decide >`u64::MAX` numeric contract (reject clearly
  or preserve float resolution via pre-pass/typed visitor); update
  `yaml-contract.md`, `numeric_scalar_resolution_is_pinned`, parser options
  and consumers (`chv-agent-runtime-ch` cloud-init YAML, BFF
  architecture-designer parse errors); audit fixtures/examples/UI YAML for
  quoted numerics/local tags/unit structs; add regression tests; remove the
  Dependabot 3.x ignore rule (#1025). Not release-blocking; no contract change
  inside a dependency roll.

**P5-P3 — #1028 dedicated `chv-stord` user (option A).**

- Only after stable plus a **named hardware validator (owner + host)**; do not
  self-attest. Implement unit/user/group/socket/volume/config/device
  separation with upgrade migration/rollback and idempotent installer reruns;
  cross-UID tests for socket traversal/auth, `stord.toml` group read, volume
  open/read/write by `chv-stord`/Cloud Hypervisor/`chv`, disk device access
  without KVM; matching `.deb`/`.rpm` smoke assertions; docs updates. Require
  fresh clean install/upgrade, child lifecycle/KVM, restarts/rollback, a new
  product RC + fresh 21–30 day Stage C window, and high-risk isolation
  disclosure. No qualification claim on filing.

**P5-P4 — #1059 bare-metal KVM and host reboot/power-cut.**

- Record maintainer ruling on whether this is a v0.4.0 stable-promotion gate
  or a disclosed post-v0.4.0 production-hardening gap. Only with a funded
  bare-metal qualification host/self-hosted runner and power-control/IPMI/PDU
  or approved sysrq path, add legs for clean host reboot with running VMs,
  unclean power cut, and multiple concurrent VMs through lifecycle; capture
  BAREMETAL-tier evidence with exact versions/commands/failures; update §7/§9
  only after results. Otherwise keep the disclosed non-claim; do not fabricate
  runner or results.

**P5-P5 — #1051 pure module splits.**

- Coordinate with active L2/L3/C4 hot files to avoid conflicts. Start with
  low-conflict, behavior-neutral slices: extract inline tests from
  `process.rs`/`reconcile.rs` and/or split `cellhv-core-store` into coherent
  modules; then split `orchestrator.rs`, `agent_server.rs`, and
  `cmd/chv-agent/src/main.rs` after active retirement/migration work settles.
  One PR per file, public API unchanged, full workspace nextest/clippy/doctest/
  build gates. Not a release blocker; no behavior change.

**P5-P6 — #186 backlog.**

- No implementation in Phase 5. Keep pending maintainer rulings on
  adopt/defer, naming, live vCenter scope, and fixture access; do not start
  without an approved deterministic import/assessment contract and test
  fixture.

## 5. Dependency order and sequencing

1. **Immediate (parallel, start now):**
   - P5-R1 Stage C day-2+ operation and P5-R2 preparation.
   - P5-U1 manual keyboard/screen-reader/reflow verification and Axe
     incomplete review; P5-U2 human study recruitment/scheduling (or explicit
     maintainer decision if unavailable).
   - P5-L1 CP node-control operation truth gap.
   - Metadata/hygiene updates (§6) and maintainer rulings (§7); many L/C
     slices need these decisions before coding.
   - P5-C2 E08 branch rebase/port review can begin because #1099 is already on
     `main`; do not open PR until #893 blockers are fixed/tested.
2. **Wave 1 — concrete parity/evidence slices:**
   - P5-L2 row 10 copy lane (after L1 if touching shared CP/store seams).
   - P5-L4 row 4 generation exposure/restore boundary (independent of E09;
     coordinate BFF/UI contracts).
   - P5-C1 E07 portable/lease/cross-host evidence and any resolver/attach
     fixes it uncovers.
   - P5-C3 E04 running-VM snapshot/restart/cross-node slice.
   - P5-C4A E09 design/contract and Core admission/preflight slice.
3. **Wave 2 — integration and lab lanes:**
   - P5-C2 E08 merge after rebase + blocker tests; then 3-node nested-lab
     local→NFS/start-on-node-b/rollback lane and close #893/#870 when proven.
   - P5-C3 E04 lab lane; P5-C1 E07 lab lanes (3-host and 5-node if capacity);
     update #480 rows incrementally.
   - P5-L3/L5 approved row 8/9 and storage-class implementations/removals
     after rulings; P5-L6/C4B Core migration/re-homing/drain implementation
     follows C4A approval.
   - P5-C4C core-managed migration nested-lab lane after C4B.
4. **Wave 3 — closure/gates and conditional work:**
   - P5-U1/U2 final evidence report and defect fixes; #1123/#1133/#1117
     disposition.
   - P5-C5 E14 gate review; implementation only if E09 M4 and E11
     prerequisites pass.
   - P5-C6 metadata/prep and #480 gap reconciliation; P5-P5 #1051
     low-conflict splits when hot files settle.
   - P5-P1/P2/P3/P4 only when post-stable trigger/hardware/ruling allows;
     P5-R2 stable promotion only after Stage C exit checklist.
5. **Merge discipline:** one worktree/branch per slice; implement, review
   independently until `NO FINDINGS`, rerun affected checks, push/open PR
   only after review, require fresh green CI on exact head, merge
   sequentially. For same-account direct merges, use the documented
   protect-main backup/disable/expected-SHA/restore/verify cycle and verify
   protection active. Rebase overlapping branches and rerun checks/review on
   resolution.

## 6. Issue metadata and hygiene actions

These are docs/metadata maintenance, not closure-by-prose:

1. Update **#866** body/comment to current `main`: stopped snapshot/clone and
   post-cut rows 3/4/17 landed; remaining running-VM `SnapshotVm`, mid-copy
   restart recovery, cross-node denial/5-node. Keep open until P5-C3 evidence.
2. Update **#869/#893** wording: #1099 `export_ref` registry/resolver is on
   `main` post-rc.23; remaining work is runtime portable/cross-host/lease
   evidence and E08 integration/recovery blockers, not "E07 has not delivered
   export_ref".
3. Update **#871** with current boundary: legacy lab lane proven; core-managed
   `migrate_vm`/`cancel_migration` unimplemented; missing capacity/CPU/seed
   preflight, shared GARP, blackout measurement; link rows 5–6/P5-C4.
4. Update **#875** dependency metadata: E14 supersedes E12 and is included;
   keep E13 terminal/scale/field gate.
5. Update **#1112** with Phase 3 docs landing (`16c52d30`) and current gate
   E09 M4 + E11 key-separation prerequisites; no implementation claim.
6. Update **#1059** with the gate-status question/ruling reference and the
   disclosed non-claim.
7. Update **#1117/#1123/#1133** only with actual manual/human evidence or an
   explicit maintainer outstanding decision; do not close from automated
   checks.
8. After each merged slice, comment with commit/tests/evidence and update the
   retirement checklist/lane evidence in the same review loop; keep #480 open
   with per-lane gaps.

## 7. Decisions required (maintainer rulings)

1. **Rows 1/3/16 non-local/qcow2/attached storage classes:** implement
   backend-qualified Core paths or explicitly unsupported disposition/removal?
   Coordinate with E07/E08/E11; no all-class retirement claim without ruling.
2. **Row 8/9 per-surface dispositions:** approve the #1134 table's
   implement-vs-unsupported disposition and caller/handler removal sequence,
   especially network lifecycle/AttachNetwork/DetachNetwork, power button,
   coredump, overlay update, desired-state apply routes, cancel migration, and
   GARP.
3. **Row 4 restore boundary:** approve VM `desired_generation` read exposure
   contract and which broader snapshot-restore cases (if any) are implemented
   vs explicitly unsupported.
4. **#974 product policy:** delete row/tombstone vs retain tombstone for
   never-materialised boot volumes while preserving #792 retention and
   artifact-proof/lease-veto rules.
5. **#1059 gate status:** bare-metal KVM/reboot/power-cut as a stable
   promotion gate vs disclosed post-v0.4.0 production-hardening gap, and
   whether/when a bare-metal runner and power control are funded.
   **Decided 2026-12-22 (maintainer ruling):** nested virtualization on the
   current host is the project truth; passing nested runs are assumed
   equivalent to hardware, and the separate bare-metal/reboot/power-cut legs
   are waived. See `docs/specs/cluster/cluster-qualification-spec.md` §5.
6. **#1028 validator:** name hardware validator owner/host before option A
   work; confirm it starts only after stable and requires a new RC/Stage C
   window.
7. **UX qualification:** identify manual keyboard/screen-reader reviewers and
   human-study participants (≥3 unfamiliar + ≥2 experienced where available),
   or explicitly record the evidence as outstanding and keep #1123/#1133/#1117
   truthful.
   **Decided 2026-12-22 (maintainer ruling):** the remaining real-AT and
   operator-session gaps are explicitly waived; automated evidence plus the
   recorded blanket user confirmation are accepted for closure of
   #1187/#1123/#1133/#1175/#1117. See
   `docs/evidence/webui-ux/evidence.md` § Status.
8. **E14 start gate:** confirm E09 M4 and E11 key-separation prerequisites
   remain mandatory (or approve an explicit amendment with scope/evidence
   rationale) before P5-C5 implementation.
9. **#865 E03 environment:** fund/identify a real/emulated VLAN trunk/uplink
   isolation environment or keep deferred; do not half-build.
10. **#186 backlog:** adopt/defer and naming/live-vCenter/fixture rulings; no
    implementation until resolved.

## 8. Validation and discipline

Use the cheapest relevant validation first, then the full repository gate
before merge:

```bash
# Rust/BFF/control-plane slices (targeted first)
cargo check -p <package>
cargo test -p <package>
cargo clippy -p <package> --all-targets -- -D warnings
# proto changes: cargo build --workspace (never hand-edit gen/rust)

# UI slices (Node 22.17+ via recorded toolchain path)
npm --prefix ui run check
npm --prefix ui test
npm --prefix ui run build
# targeted Playwright/real-BFF cases for affected slice

# Repository gates before merge
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo build --workspace
git diff --check
make docs-check
# If status.yaml ever changes: python3 -B scripts/check-release-status.py --write (not planned)
# Packaging/release changes only: read docs/release/PIPELINE.md and run relevant package/smoke gates
```

- Start from bounded scope on `origin/main`; do not rediscover the repository
  or edit generated `gen/rust/`. Use structured errors, `tracing`, no panics in
  service code; preserve E07/#1099 resolver, operation-scoped leases/claims,
  idempotency/generation fences, and ADR-014 wire/schema compatibility.
- High-risk changes (data-loss/data-protection paths, isolation/sandboxing,
  mTLS/authz, lifecycle/authority, migrations, privilege grants, network
  isolation, storage migration) require CONTRIBUTING.md disclosure and linked
  verification evidence in the PR.
- Preserve qualification tiers and non-claims exactly: lab/nested/container/
  mocked evidence is never promoted by prose; E07 remains interim, E08 is not
  live migration, E04/E09/E11/E13/E14 are not qualified from unit/legacy
  evidence; legacy `migration.live` stays fenced; #1050 stays OPEN/NO-GO until
  its seven exit criteria pass; #873 stays fenced until its own criteria pass.
- Keep product work on `main`; only classified blocker/docs changes go to
  `release/0.4` with an explicit `Window restart` decision. Never move
  immutable tags/assets or rewrite release artifacts.
- Lab runs stay isolated from host rc.23 services/config; raw lab artifacts
  under `/tmp/opencode/lab` are lab-only, not release evidence or retained
  release assets.

### Phase 5 completion criteria

- rc.23 Stage C window is operated with real day-2+ records and zero unresolved
  blocker-class defects; stable is tagged only if all promotion gates pass
  (or a classified successor RC is handled with a window-restart decision).
- #1123/#1133 manual a11y/usability evidence is recorded with real
  observations, or an explicit maintainer decision truthfully records it
  outstanding and #1117 status is accurate.
- P5-L1 node-control operation truth gap is fixed/tested; P5-L2 Core-native
  copy lane is reviewed/proven; P5-L4 generation exposure/restore boundary is
  implemented/documented; P5-L3/L5 approved dispositions are implemented with
  checklist updates; #1050 remains open unless all seven exit criteria pass.
- P5-C1 E07 portable/lease/cross-host evidence is recorded; P5-C2 E08/#893
  blockers are fixed, merged, and lab-laned; P5-C3 E04 residual slice/evidence
  is recorded; P5-C4A design/contract and first Core slice are merged, with
  C4B/C4C progressed only after review or remaining gaps explicitly recorded;
  #480 has an updated per-row evidence/gap ledger.
- E14 remains gated unless E09 M4/E11 prerequisites pass; E10/E11/E03 keep
  their gates; #1123/#1133/#1117 are not closed from automated/mocked evidence
  alone; #974/#1024/#1028 remain post-stable; #1059/#186 have recorded
  rulings; #1051 splits preserve behavior and full gates.
- Every merged slice has independent review to `NO FINDINGS`, fresh green CI
  on the exact head, high-risk disclosure where required, and no release/tag/
  evidence/non-claim violation.

## 9. Explicit non-goals and non-claims

This plan is a sequencing and audit artifact. It does not close #1050, delete
legacy handlers/reconcilers/adapters/copy lane, remove `apply_network_policy`,
collapse `AgentAuthorityMode`, un-fence backup/E11 or legacy migration, claim
E07/E08/E09/E11/E13/E14 qualification, turn lab/mocked/legacy evidence into
production or release proof, tag stable `v0.4.0`, move rc.23 tags/assets, or
change release status. It does not implement E14/E10/E11/E03 against unmet
dependencies, does not implement #974/#1024/#1028 before stable, and does not
claim bare-metal, HA, automatic failover, blackout SLO, human usability, or
WCAG conformance that has not actually been measured.
