# Wave 8 open-issue analysis and next-phase execution plan (2026-12-27)

**Status:** bounded analysis, triage, and execution plan. Planning/documentation
only; no production code, proto/generated Rust, migration, capability
advertisement/enablement, qualification claim, issue closure, or release status
is changed by this document.

**Baseline:** `origin/main@50fd56eb` (`Merge pull request #1304 from
o3kio/evidence/1256-hugepages-live-qual`). Current migration heads are Core
`0019_inject_nmi_operation.sql` and CP `0115_vm_snapshot_lifecycle.sql`; next
free slots are Core `0020` and CP `0116`.

**Predecessors and authoritative inputs:** Wave 7 is merged and recorded in
[`2026-12-27-wave7-open-issue-blocker-fixes-and-qualification-plan.md`](2026-12-27-wave7-open-issue-blocker-fixes-and-qualification-plan.md);
Wave 6 is recorded in
[`2026-12-27-wave6-open-issue-qualification-and-hugepages-plan.md`](2026-12-27-wave6-open-issue-qualification-and-hugepages-plan.md).
This plan also builds on the merged
[B4.1 planning note](2026-12-27-1204-b4-1-create-time-reservations-planning-note.md),
[#1208 image-upload design](2026-12-24-1208-image-upload-design.md),
[#1213 ISO/boot-order plan](2026-12-24-1213-iso-cdrom-boot-order-plan.md), and
[#974 reclamation plan](2026-12-24-974-never-materialised-boot-volume-reclamation-plan.md).

Release truth is unchanged: stable `v0.3.0`, candidate `v0.4.0-rc.23`,
Stage C window opened 2026-12-18 (earliest close 2027-01-08), `qualified:
false`. See [`docs/release/status.yaml`](../release/status.yaml).

## 1. Wave 7 outcomes that shape Wave 8

Wave 7 merged six PRs (`#1299`–`#1304`) and closed no issue. No open PRs
remain. Its actual outcomes are:

| Wave 7 lane | Issue | Merged outcome |
|---|---|---|
| L1a | `#1246` | PR `#1301` — confirmed that pinned Cloud Hypervisor v53.0's production-default seccomp kills the migration TLS worker on `SYS_open`; identified v54.2 as leading candidate, rejected v55.0 (`SYS_restart_syscall`, syscall 219), documented the two v53.0 advisories fixed in v54.2, and added a default-seccomp launch guard. **No pin move and no qualification claim.** |
| L2 | `#1253` | PR `#1302` — fixed snapshot destination-leaf creation and sanitized CH error surfacing, added CP `0115_vm_snapshot_lifecycle.sql` row/task linkage and truthful `creating`/`ready`/`failed` reconciliation, and added truthful observed `Stopped` after proven clean stop without weakening the restore gate. Targeted tests/clippy passed; **no live requalification yet.** |
| L2b | `#1253` | Not delivered. Direct-kernel snapshot/restore live requalification on current main and cross-host migration remain unproven. |
| L3 | `#1256` | PR `#1304` — bounded live 2 MiB hugepage evidence on the pre-fix candidate `ed120532` (`scenario_rc=0`, `qual_errors=0`, but four blocker/defect warnings): exact allocation, stop/start persistence, reservation/delete release, inventory withdrawal/recovery, and Core capacity serialization were proven. Snapshot/restore was blocked by pre-`#1302` defects; 1 GiB allocation, cross-node migration, and guest health for the 128 MiB VM F remain unqualified. **Live defect:** CP/BFF `StartVm` tasks reported `Succeeded` while Core refused one start for `HUGE_PAGE_CAPACITY_EXHAUSTED` and BFF showed `power_state=Running`/`runtime_status=Stopped` with no CH process. Slices 3–4 remain unimplemented. |
| L4 | `#1203` | PR `#1303` — production-default online-resize gate refusal was proven live (HTTP 501 `FEATURE_UNAVAILABLE`, no journal/DB/backing changes; malformed fields 400). A diagnostic-enabled full-stack run exposed four failure modes across **three defect categories**: (1) offline attach handle mismatch and missing `image_type` causing CH sector-0 write refusal; (2) `ProjectingCoreRuntime::execute` skips projection for non-null Core results, so online attach/resize results do not reach NodeCache and post-resize observed generation stays stale; (3) wrong attachment id enters a non-terminal `RetryPending` loop with no Core operation row. No clean qualification. |
| L5 | `#1204` | PR `#1299` — B4.1 create-time reservations planning note. All B4 maintainer §9 rulings remain unresolved; no implementation or migration slot taken. |
| L6 | `#974`, `#1208`, `#1213` | Maintainer decisions for `#1208` (D1–D8) and `#1213` (decisions 1–7) were recorded on 2026-12-27 and their `decision-blocked` labels removed. `#974` remains decision-blocked. No code started. |
| L7 | `#1051`, `#1050` | Optional backlog increment not executed. No retirement claim. |

Wave 7 did not create separate tracker issues for the new product defects; the
defects are recorded in the existing `#1203` and `#1256` issue/evidence bodies.
Wave 8 therefore carries them as explicit implementation and requalification
lanes rather than inventing duplicate issues.

## 2. Open-issue inventory (30 issues at baseline)

Open issues were re-checked against GitHub and merged history on 2026-12-27.
All 30 issues are accounted for:

| Issue | Disposition | Current state and Wave 8 action |
|---|---|---|
| `#186` | Design-first backlog | VMware assessment/offline import contract. Not a Wave 8 lane. |
| `#480` | Lab backlog | Full-stack nested-virtualization multi-node scenario. Not a Wave 8 lane. |
| `#865` | Epic/design-first | E03 VLAN-aware cluster networking. Not a Wave 8 lane. |
| `#866` | Epic/qualification-gated | E04 snapshot/clone in core-managed mode. Distinct from `#1253`; not a Wave 8 lane. |
| `#869` | Epic/qualification-gated | E07 NFS storage class with single-writer lease. Not a Wave 8 lane. |
| `#870` | Epic/qualification-gated | E08 offline volume migration local to NFS. Not a Wave 8 lane. |
| `#871` | Epic | E09 live migration v1; depends on `#1246` and broader migration work. Not a Wave 8 implementation lane. |
| `#872` | Epic | E10 rolling upgrade and host evacuation. Not a Wave 8 lane. |
| `#873` | Epic/design-first | E11 backup and restore v1. Not a Wave 8 lane. |
| `#875` | Epic/field qualification | E13 hardening, scale, chaos, field qualification. Not a Wave 8 lane. |
| `#974` | **Decision-blocked** | Never-materialised boot-volume reclamation. Still needs Option A/B ruling and narrow boot-kind `DeleteVolume` authority approval. Wave 8 L9 asks for a ruling; no code before it. |
| `#1024` | Deferred post-stable | YAML parser migration to `serde-saphyr` 3.x. Post-`v0.4.0`. |
| `#1028` | Deferred post-stable | Dedicated `chv-stord` user. Post-`v0.4.0` packaging/privilege work. |
| `#1050` | Tracking epic | Legacy authority retirement; OPEN/NO-GO. Rows 5/6 require P7-5/P7-6/P7-7 Core-managed migration/re-home lab qualification plus `#1246` (row 6 also needs operator enablement/runbook disposition and the remaining removal-gate decision); row 16 requires `#1203` fixes, O3 qualification, and separate O4 token/UI/CLI enablement disposition. No Wave 8 retirement claim. |
| `#1051` | Refactor backlog | Split oversized production modules. Not a Wave 8 lane. |
| `#1112` | Epic/design-first | E14 active-passive control-plane replication/recovery. Not a Wave 8 lane. |
| `#1193` | Tracking epic | Day-2 operations and ergonomics; stays open while children (`#1203`, `#1204`, `#1208`, `#1213`) remain. |
| `#1203` | **P0 defect fixes + P1 requalification** | Wave 8 L2 fixes the three Wave 7 defect categories; L4 re-runs full-stack qualification and remaining O3/fault coverage. Online resize/attach stay default-off/unqualified; no token enablement. |
| `#1204` | **Blocked on rulings** | B4.1 planning note merged; its §6 rulings (notably rows 1, 2, and 6; B4 plan §9 items 1, 2, and 6) remain unresolved. Wave 8 L9 seeks rulings; implementation cannot start silently before them. No migration expected (JSON/events-first). |
| `#1208` | **Decisions approved; implementation pending** | D1–D8 recorded 2026-12-27. Wave 8 L8 updates the design into a bounded implementation plan and implements streamed upload/delete/reclaim. No Core/CP SQL migration expected; no CP migration for v1. |
| `#1213` | **Decisions approved; implementation pending** | Decisions 1–7 recorded 2026-12-27. Wave 8 L7 updates the plan, reserves Core `0020`/CP `0116`, and implements stopped-VM ISO media and boot-order editing with default-false tokens. |
| `#1244` | Tracking epic | Next-generation control-plane roadmap; stays open while children remain. |
| `#1246` | **P1 VMM/qualification blocker** | v54.2 leading candidate but v53 pin remains; needs full `#448` D6-(b) six-leg requalification, `SYS_restart_syscall` resolution, then production-default TLS qualification. Wave 8 L6. |
| `#1253` | **P0 requalification** | Three Wave 7 fixes merged; direct-kernel snapshot/restore live evidence on current main still pending. Wave 8 L1. Cross-host migration still blocked on L6/second node; second direct-kernel image family remains gap. |
| `#1255` | Design-first backlog | VFIO PCI passthrough. Not a Wave 8 lane. |
| `#1256` | **P0 defect fix + P1 requalification** | Wave 8 L3 fixes parallel-start task-status/power-state truthfulness; L5 re-qualifies 2 MiB/1 GiB, snapshot/restore after L1, and records remaining migration limits. Slices 3–4 remain out of scope. No token qualification claim. |
| `#1257` | Design-first backlog | virtio-fs host shares. Not a Wave 8 lane. |
| `#1260` | Decision-blocked backlog | Advanced CH device backends. Not a Wave 8 lane. |
| `#1261` | Design-first backlog | AMD SEV-SNP confidential VMs. Not a Wave 8 lane. |
| `#1262` | Tracking backlog | Post-v53 CH features for next VMM requalification. Not a Wave 8 lane. |

## 3. Wave 8 priorities, sequencing, and lane map

Wave 8 has two thrusts: first, fix the life-cycle/projection truthfulness
defects exposed by Wave 7 and finish the pending qualification evidence; second,
implement the two decision-approved day-2/storage/boot features. It does not
enable any capability token, change the release status, or start blocked
`#1204`/`#974` code.

| Lane | Issue(s) | Suggested branch / worktree | Primary scope | Migration |
|---|---|---|---|---|
| L1 | `#1253` | `evidence/1253-snapshot-restore-requal-wave8` / `/tmp/opencode/chv-wave8-1253` | Full-stack direct-kernel snapshot/restore requalification on current main | None |
| L2 | `#1203` | `fix/1203-fullstack-resize-defects` / `/tmp/opencode/chv-wave8-1203-fixes` | Three defect slices: Core-result projection, offline attachment identity/`image_type`, terminal-vs-retry classification | None |
| L3 | `#1256` | `fix/1256-startvm-task-power-truth` / `/tmp/opencode/chv-wave8-startvm` | Parallel-start `StartVm` task-status and BFF power-state truthfulness fix with regression tests | None |
| L4 | `#1203` | `evidence/1203-online-resize-requal` / `/tmp/opencode/chv-wave8-1203-qual` | Full-stack online resize/attach requalification after L2, plus remaining O3/fault/lifecycle gaps | None |
| L5 | `#1256` | `evidence/1256-hugepages-slice2-requal` / `/tmp/opencode/chv-wave8-1256-qual` | Slice-2 follow-up live qualification: 1 GiB, snapshot/restore, parallel-start, explicit migration gaps | None |
| L6 | `#1246` | `evidence/1246-v54-requal` then conditional `fix/1246-v54-pin-tls` / `/tmp/opencode/chv-wave8-1246-*` | `#448` D6-(b) six-leg VMM requalification, conditional pin move, production-default TLS requalification | None |
| L7 | `#1213` | `feat/1213-iso-media-boot-order` / `/tmp/opencode/chv-wave8-1213` | Stopped-VM ISO media attach/detach and boot-order editing, default-false gates, CLI/UI, tests/evidence | Core `0020`, CP `0116` |
| L8 | `#1208` | `feat/1208-streamed-image-upload` / `/tmp/opencode/chv-wave8-1208` | Streamed image upload through BFF/CP/agent/stord with checksum, quota, node-locality, and safe delete/reclaim | None expected; next unrestricted slot only if proven necessary |
| L9 | `#1204`, `#974` | No implementation branch | Maintainer decision checkpoints; conditional B4.1 implementation only after required rulings | None now |

**Suggested order and dependencies:**

1. **L1, L2, and L3** start first (L1 is lab-only; L2/L3 are code fixes).
   L2 touches `crates/chv-agent-core/src/projection.rs`; L3 touches
   `crates/chv-agent-core/src/agent_server.rs` and the control-plane lifecycle
   path. L2 Defect C and L3 both touch
   `crates/chv-controlplane-service/src/orchestrator.rs`: assign one owner or
   land L2 Defect C before rebasing L3, and do not run overlapping edits in
   parallel.
2. **L4** starts only after L2 has merged. **L5** starts after L3 has merged
   and `#1253` L1 has established the current snapshot/restore baseline (or
   explicitly records that the coupled snapshot leg could not run).
3. **L6a** can run in the exclusive lab in parallel with code lanes. **L6b**
   (pin move and TLS qualification) starts only after all six requalification
   legs pass and the `SYS_restart_syscall` gap is closed or explicitly
   dispositioned; otherwise the pin stays on v53.0 and `#1246` stays open.
4. **L7 and L8** can update their plans early, then implement in parallel when
   their shared BFF/router/UI hunks are coordinated. L7 claims migration slots
   Core `0020`/CP `0116`; L8 does not use those slots.
5. **L9** is docs/decision only. `#1208`/`#1213` decisions are already recorded
   and must not be reopened by this plan.
6. Backlog epics, design-first items, post-stable items, and optional refactors
   are not Wave 8 lanes and must not block L1–L8.

## 4. Shared rules

- Every branch starts from current `origin/main@50fd56eb` (or a reviewed rebase
  onto the then-current main). Do not stack unrelated lanes. One owner per
  shared file/hunk; coordinate `projection.rs`, `agent_server.rs`,
  `orchestrator.rs`, BFF routes/errors, and UI components explicitly.
- Do not edit `CHANGELOG.md`, `Cargo.lock`, `ui/package-lock.json`, historical
  migrations, or pinned historical migration hashes. Never hand-edit
  `gen/rust/`; regenerate via a workspace build and commit only affected output.
  Proto changes require `buf` checks where available.
- **Evidence lanes (L1, L4, L5, L6a/L6b)** are docs/evidence-only for production
  behavior. If a live run exposes a product defect, stop, record the failure,
  and either fix it in a separately disclosed implementation slice with
  regression tests or leave the gap explicit. Never change production behavior
  merely to make evidence pass. Passing unit tests alone are never
  qualification.
- **Seccomp/migration rule:** `--seccomp false`, `--seccomp log`, and
  `--seccomp errno` are diagnostic/weakened modes and are never qualification,
  never a production default, and never part of a fix that weakens isolation.
  The production launch shape continues to use Cloud Hypervisor default
  seccomp.
- **Authority/fail-closed rule:** preserve Core single-writer authority, typed
  refusals, fail-closed behavior, and existing legacy fences. Do not add legacy
  fallbacks or capabilities. In particular, do not weaken the BFF restore
  power gate, stord attachment identity checks, or operation ambiguity
  handling to make a defect disappear.
- **Truthful qualification rule:** keep issues open and state exact gaps when
  acceptance criteria are not met. Do not claim qualification from diagnostic
  build flags, host-side workarounds, restarts, fake/mock paths, bounded subsets,
  or automated tests alone.
- **Capability rule:** Wave 8 does not enable, advertise, or claim support for
  any capability token. `online-volume-resize`, `online-volume-attach`,
  `online-nic-attach`, `live-update-vcpus`, `live-update-memory`,
  `hugepage-accounting` (gating-only), `iso-media-attach`,
  `boot-order-ordering`, and migration capability tokens remain default-off or
  unadvertised as currently governed. L7 implements the tokens as default-false
  and does not advertise them; L8 preserves the existing gate/refusal semantics
  and maps old-node `UNIMPLEMENTED` to typed `FEATURE_UNAVAILABLE`/501.
- **High-risk disclosure:** L2/L4 (storage data path, attachment identity,
  lifecycle authority), L3/L5 (lifecycle/power-state truthfulness), L6 (mTLS,
  migration path, VMM security pin), L7 (host-file exposure/media read path),
  L8 (streaming data path, quota/budget, delete/reclaim), and later L9 B4.1
  work require the `CONTRIBUTING.md` high-risk disclosure and linked
  verification evidence.
- PRs use `Refs #<issue>` only (never closing keywords), include exact scope,
  tests/evidence, and explicit non-claims. Commit messages are signed. Run an
  independent read-only review loop, fix all findings, and re-review until
  `NO FINDINGS`.

## 5. Migration reservations and sequencing

Current heads confirmed at baseline: Core `0019_inject_nmi_operation.sql` and
CP `0115_vm_snapshot_lifecycle.sql`. Next free slots: Core `0020`, CP `0116`.

- **L7 (`#1213`) — reserve Core `0020` and CP `0116` now.** The existing
  `#1213` plan expects one Core migration (operation-kind `CHECK` expansion plus
  `attachments.kind='media'` and indexes) and one CP migration (media desired
  state and boot-order carrier). Before creating the files, confirm one
  migration each is sufficient, update the phase-D migration table, add the
  new immutable files, register them in the Core store/migration lists, and
  pin them in `tests/fixtures/immutable-migrations.sha256`. Do not edit or
  reorder historical migrations.
- **L8 (`#1208`) — no Core or CP SQL migration expected.** The base design uses
  existing `images` rows, additive proto messages, and stord-local durable
  operation/claim state. D5 explicitly selects no CP migration for v1. If
  implementation evidence proves a Core/CP SQL migration unavoidable, **stop**
  and reserve the next unreserved slot after L7 (`Core 0021` / `CP 0117`),
  update this reservation table before opening the PR, and do not collide with
  L7's slots. Do not use L7's slots opportunistically.
- **L1, L2, L3, L4, L5, L6:** no migration expected; do not create or edit
  migration files. If a defect fix proves a schema change unavoidable, stop and
  return for an explicit slot reservation rather than taking a number silently.
- **L9 (`#1204`, `#974`):** JSON/events-first; no migration is expected for
  B4.1 and no slot is taken now. If a later approved B4.1 implementation proves
  a durable column necessary, use the then-next free slot after the recorded
  L7/L8 outcomes and update the reservation table. `#974`'s existing plan
  expects one additive CP migration for durable create-transaction boot-volume
  ownership if its product ruling is approved; it takes no slot now and must
  use the then-next free CP slot after the recorded L7/L8 outcomes once ruled.
- No lane may edit a historical migration or a pinned historical hash entry.
  Any new migration must be additive, immutable once merged, and pass migration
  immutability/repository tests.

## 6. Lane L1 — `#1253` direct-kernel snapshot/restore requalification (P0)

### Existing state and gap

Wave 7 L2 merged the three snapshot/restore blockers (destination leaf and CH
error surfacing, `vm_snapshots` lifecycle linkage/reconciliation with CP
`0115`, and truthful observed `Stopped` after proven clean stop). No live
requalification was run after those fixes. The existing evidence
([`adr-022-direct-kernel-1253-snapshot-migration.md`](../evidence/adr-022-direct-kernel-1253-snapshot-migration.md))
records the pre-fix blockers and must not be treated as current qualification.

### Scope (evidence-only)

- Start a fresh evidence branch from current main and re-run the bounded
  nested-KVM full-stack direct-kernel snapshot/restore lane
  (`chvctl -> BFF -> CP -> agent -> nwd`, production-default binaries, real
  KVM):
  - snapshot create succeeds with task terminal `Succeeded`, `vm_snapshots`
    row terminal `ready`, exact confined artifacts (`config.json`,
    `memory-ranges`, `state.json`), and exact persisted boot
    identity/digest/cmdline/artifact paths/platform identity preserved;
  - restore refusal matrix reaches Core validation and returns the expected
    typed `BOOT_*`/validation refusals (missing/corrupt/mismatched snapshot
    config, boot identity, payload, artifact set, object digest, **no firmware
    fallback**, and ADR-022 §9 destination resolution), with no restore
    marker/staging/spawn and unchanged persisted bundle; use non-vacuous
    snapshot-local mutations where applicable;
  - terminal failure reconciliation (`failed` row, bounded error metadata,
    restart/concurrent reconciliation idempotence) is exercised live where the
    lab can cause a bounded failure, without corrupting successful artifacts;
  - successful restore/resume from a valid snapshot: restored-paused CH spawn,
    marker consumption/clear, resumed guest with same boot identity and
    heartbeat continuity (not a cold respawn).
- Record exact commit, artifacts, commands, markers, hashes, logs, durations,
  and explicit non-claims in a dated addendum or linked evidence file.
- Do **not** attempt or claim cross-host migration in L1; it remains blocked on
  L6 (`#1246` pin/requalification) and a second node/artifact distribution.
  Second direct-kernel image family and post-hardening cloud-init/userspace/
  networking/firmware legs remain explicit gaps unless the lab supports them.
- If a live defect appears, stop and record it; a fix is a separately disclosed
  slice, not part of the evidence PR.

### Boundaries and completion

`#1253` stays open and CODE-SUPPORTED/UNQUALIFIED until all acceptance gaps
(including migration and broader guest coverage) are genuinely proven. No
production code, migration, token, or release change. `make docs-check` and
independent review to `NO FINDINGS`.

## 7. Lane L2 — `#1203` full-stack online resize/attach defect fixes (P0)

Wave 7 L4 exposed three defect categories. They must be fixed with regression
tests before requalification. Implementation branches/commits may be split into
independently reviewable slices A/B/C, but must not weaken fail-closed checks.

### 7.1 Defect A — project non-null Core results for online attach/resize

**Observed root cause:** `ProjectingCoreRuntime::execute` in
`crates/chv-agent-core/src/projection.rs` invokes compatibility projection only
when the inner runtime returns `Ok(None)`, and an existing test asserts that
`Ok(Some(_))` results are returned with no projection. Online attach and
successful online resize return `Ok(Some(result_json))`; therefore
`cache.project_attach_disk` / `ResizeVolume` projection never runs, leaving
NodeCache without the attachment or with stale observed volume generation.

**Required fix scope:**

- Define an explicit per-command policy for projecting successful operations
  that return a result payload. At minimum `AttachVolume` and `ResizeVolume`
  (including online attach/resize) must project their desired/cache state while
  the inner `Result` payload is returned unchanged; non-projection terminal
  result commands must keep their existing no-projection behavior.
- Preserve projection as best-effort downstream of Core execution: projection
  or cache-save failures warn and skip, never change the executor outcome, and
  never fabricate success.
- Ensure online attach immediately makes the projected disk/attachment
  available in NodeCache so an immediate online resize does not spuriously
  fail with `RESIZE_ATTACHED_VM_REQUIRED`, and post-resize observed
  generation/capacity cache state converges immediately (before any agent
  restart) for later online resize checks.
- Add regression tests in `projection.rs`/`cache.rs` and relevant Core runtime
  tests for non-null online attach projection, post-resize observed generation
  convergence, in-memory and persisted NodeCache, and unchanged returned result.
  Update the existing non-`None`-result test to retain coverage for commands
  that truly have no projection rather than asserting a blanket skip.

### 7.2 Defect B — offline attachment identity and missing `image_type`

**Observed root cause:** The Wave 7 diagnostic offline attach path used no
explicit Core attachment id when opening stord, so stord recorded the local
backend handle `local-<volume_id>-<volume_id>.img` as the session
`attachment_handle`, while the projected disk/online resize carried a different
attachment identity. The resulting online resize was refused with
`online resize attachment_id '...' does not match active session handle
'local-...img'`. The offline-staged disk also lacked `image_type` in
`vm-config.json`; Cloud Hypervisor v53.0 path autodetection disabled sector-0
writes and refused guest `mkfs`/writes. The compatibility projection
`storage_disk_json` only emits `image_type` inside the NFS block, so a local
top-level declared type is not preserved in the projected disk shape.

**Required fix scope:**

- Establish one coherent durable attachment identity for stopped/offline attach
  and online operations. Preserve stord's separation between protocol
  `attachment_handle` (explicit attachment id) and backend handle; do not
  weaken or bypass `validate_online_resize_session`. Offline/stopped attach
  must bind the open session to the same durable attachment identity the Core
  definition and later online operation use, while keeping existing replay,
  legacy-null-handle, and copy-session refusals intact.
- Preserve and emit the effective image type for local raw disks through cache
  projection, persisted stopped/offline disk config, and CH payload generation.
  Explicitly declared/known raw attachments must carry `image_type: Raw` (or
  the correct declared type) rather than falling back to CH autodetection that
  disables sector-0 writes. Keep existing unreserved/pre-change payload bytes
  compatible where the contract requires absent fields, and never invent a
  type for an unknown declaration.
- Audit the path end to end across CP/Core attachment creation,
  `chv-stord-core` open/session identity, `chv-agent-runtime-ch` stopped/online
  attach payload/config persistence, and `chv-agent-core` cache/spec
  projection; update the specific owner of each mismatch rather than adding
  compensating accepts in multiple layers.
- Add regression tests proving offline attach followed by online resize uses
  matching durable identity, no stord handle-mismatch refusal occurs, CH payload
  and persisted config include the explicit image type, guest sector-0 writes
  are not disabled, and mismatched/unknown attachment identities still fail
  closed.

### 7.3 Defect C — terminalize deterministic pre-execution refusals, keep ambiguity observed

**Observed root cause:** A wrong attachment id returned a stord validation
`Conflict` before any Core operation journal row was created. The CP
execution-observed dispatch error arm classified it as "execution state is
unknown", scheduled retry, and observed no Core row (`NotFound`), leaving the
operation non-terminal in `RetryPending` with unbounded `dispatch_attempts`
while desired generation advanced and the backing file remained unchanged.

**Required fix scope:**

- Distinguish deterministic pre-execution validation/refusal errors from truly
  ambiguous dispatch outcomes. An error returned before any Core journal row is
  created (for example attachment-id mismatch or a typed validation/conflict
  refusal) must terminalize the CP operation with a truthful typed error
  code/message and no side effects, not loop indefinitely in `RetryPending`.
- Preserve fail-closed observation for genuinely ambiguous outcomes: transport
  failure/timeout after dispatch, lost reply, `OutcomeUnknown`, or a journal row
  that may exist but is unreadable must keep the existing non-terminal
  observation/retry/`InspectRequired` behavior and must never be converted to a
  false success or a blind retry.
- Review the dispatch-error classification in
  `crates/chv-controlplane-service/src/orchestrator.rs` and the agent/stord
  error mapping that produces these responses. Do not special-case only one
  message string; use typed error classes and prove the operation row/claim
  state before deciding terminal vs ambiguous. Ensure existing stale-generation
  and malformed-request boundaries stay truthful and desired-state semantics
  remain coherent for failed operations.
- Add regression tests: wrong/mismatched attachment id with no Core operation
  row reaches terminal `Failed` with the expected typed refusal and no retry
  loop; backing/guest state unchanged; ambiguous/lost-reply dispatch remains
  non-terminal and observed; terminal replay/idempotence; no regression for
  partial storage-grown/device-pending same-operation retry.

### Deliverables, boundaries, and validation for L2

- Targeted tests/checks for every touched package
  (`chv-agent-core`, `chv-agent-runtime-ch`, `chv-stord-core`,
  `chv-controlplane-service`, `chv-webui-bff` if touched),
  `cargo clippy ... --all-targets -- -D warnings`, fmt, and full workspace
  gates before completion. High-risk disclosure mandatory (storage data path,
  lifecycle authority, attachment/session isolation). No migration unless
  explicitly proved and reserved; no token enablement.
- Online resize/attach remain default-off/unqualified after the fixes until L4
  evidence passes. `#1203` remains open.

## 8. Lane L3 — `#1256` parallel-start `StartVm` task/power truthfulness fix (P0)

### Existing state and root cause

Wave 7 L3 evidence proved Core capacity serialization for simultaneous starts
(B succeeded, C failed `HUGE_PAGE_CAPACITY_EXHAUSTED`; CH count B=1/C=0) but
both CP/BFF `StartVm` tasks reported `Succeeded`, and BFF later showed C
`power_state=Running`, `runtime_status=Stopped`, no observed power state, and
no C CH process. The Core-managed `start_vm` handler in
`crates/chv-agent-core/src/agent_server.rs` uses `core_accept_ack_result`, which
reports `"ok"` on mere `Accepted`/`Running` submission rather than the terminal
Core outcome (unlike stop/snapshot handlers using
`core_accept_ack_result_wait_for_terminal`). The control plane then records
success before Core terminal failure, and stale/lifecycle projection leaves an
inconsistent BFF power view.

### Scope

- Make explicit `StartVm` report/derive its CP task status truthfully from the
  terminal Core operation outcome. Use a bounded wait/observation path
  consistent with the existing #1079 stop/snapshot pattern or CP execution
  observation; `Accepted`/`Running` must not be reported as success. A Core
  terminal `Failed`/`Unsupported` must produce a terminal CP/BFF task failure
  with the journaled typed error code/message (for example
  `HUGE_PAGE_CAPACITY_EXHAUSTED`) and no false `Succeeded`.
- Ensure BFF VM projection/read view after a failed or ambiguous start does not
  claim `power_state=Running` while runtime/observed state says Stopped or
  unknown. Preserve real observed power semantics from `#1253` fixes; do not
  fabricate `Stopped`/`Running`.
- Audit the StartVm path and any sibling accept-only lifecycle dispatch path
  exposed by the same issue; fix only what is needed for truthful StartVm
  semantics in this lane (do not silently change unrelated async create/update
  contracts). Coordinate `orchestrator.rs` changes with L2 Defect C and
  `projection.rs` changes with L2 Defect A; one owner per shared hunk.
- Add regression tests at agent, CP, and BFF boundaries:
  - Core `StartVm` succeeds -> CP/BFF task `Succeeded` and truthful Running;
  - Core `StartVm` fails (including capacity exhaustion with no CH process) ->
    CP/BFF task terminal `Failed` with typed code, no false Running projection,
    runtime/observed state truthful;
  - ambiguous/lost-reply/timeout start stays non-terminal/inspect-observed and
    fails closed;
  - idempotent replay of failed/succeeded StartVm keeps terminal truth;
  - parallel-start serialization still yields exactly one CH for the winner and
    none for the refused VM.
- No migration expected; high-risk disclosure required (lifecycle/power
  authority, operation truthfulness). No token enablement.

## 9. Lane L4 — `#1203` full-stack online resize/attach requalification (P1)

After L2 merges, re-run full-stack qualification without host-side workarounds
or agent restarts:

- Prove production-default gate refusal remains typed HTTP 501
  `FEATURE_UNAVAILABLE` before journaling/side effects, with malformed/stale
  inputs refused as before.
- With the qualification-only internal gate enabled, prove the clean matrix:
  online attach followed immediately by online resize with matching attachment
  identity; NodeCache projection and post-resize observed generation converge
  without restart; stord growth + CH device resize + guest blockdev/ext4 growth;
  same backing/inode/VMM PID/no downtime; malformed/wrong attachment id refused
  terminally (no `RetryPending` loop); stale generation 409; no guest/backing
  mutation on refusals.
- Add the remaining O3/fault/lifecycle coverage the Wave 7 evidence left as
  automated-only where the lab supports it: lost-reply/ambiguous outcome,
  storage-grown/device-pending partial same-operation retry, agent/stord/CP
  restart inspection, lifecycle race edges, and a broader guest/filesystem/
  storage combination if available. Record non-injectable edges explicitly as
  gaps rather than claiming live coverage.
- Record exact commit, artifacts, commands, markers, hashes, logs, durations,
  and non-claims in `docs/evidence/online-disk-resize-1203.md` (dated addendum
  or linked file). Do not enable `online-volume-resize`/
  `online-volume-attach` tokens, add UI/CLI online verbs, or enter ADR-053 O4
  enablement; `#1203` stays open until the full matrix is genuinely qualified.
- If requalification reveals another product defect, stop and split a
  disclosed implementation fix; do not patch binaries/source in the evidence
  branch. Evidence-only PR; no migration.

## 10. Lane L5 — `#1256` slice-2 follow-up qualification (P1)

After L3 merges and the `#1253` L1 current baseline is established (or the
coupled snapshot leg is explicitly recorded as unavailable), re-run the
bounded slice-2 hugepage qualification on current main:

- Re-prove the Wave 7 2 MiB proven legs on current main and include the fixed
  parallel-start path: both `StartVm` task statuses and BFF power/runtime state
  must be truthful (winner Running/Succeeded; refused VM Failed with
  `HUGE_PAGE_CAPACITY_EXHAUSTED` and no CH).
- Provision a 1 GiB hugepage pool if the lab permits, or record the exact
  blocker; qualify 1 GiB validation, allocation/refusal, stop/start/delete
  release, and guest health where supported. Do not claim 1 GiB from validation
  or absent-pool refusal alone.
- Re-run snapshot/restore preservation and mismatch/occupancy legs now that
  `#1253` fixes are merged (coupled to L1); prove hugepage reservation
  preservation/refusal and explicit non-claims for any case not run.
- Record migration evidence honestly: same-node/destination capacity preflight
  refusals and existing local_precopy/storage-class refusals may be re-proven,
  but complete cross-node hugepages-only migration qualification must remain a
  gap until a second independent node/shared storage class and L6 production-
  default TLS qualification exist. Shared physical host/pool is not independent
  cross-node evidence.
- Record any remaining guest limitation (for example the 128 MiB guest panic)
  truthfully; do not claim guest health where login/marker failed.
- Update `docs/evidence/performance-profile-slice2-1256.md` with a dated addendum
  and explicit non-claims. Slices 3–4 (CPU pinning/affinity, guest NUMA/zones)
  remain out of scope. No token enablement; `hugepage-accounting` remains a
  fail-closed gate only. Evidence-only PR; no migration.

## 11. Lane L6 — `#1246` VMM requalification and production-default TLS qualification (P1)

### Existing state and blocker

Pinned Cloud Hypervisor v53.0 has two reviewed advisories fixed in v54.2
(`GHSA-3r3x-6hgg-2m38` affects `<= v54.0`; `GHSA-v7p5-939x-236r` /
`CVE-2026-149223` affects `<= v54.1`). Its production-default seccomp lacks
`SYS_open`/`SYS_stat` for the migration TLS worker; v54.2 is the leading
candidate and passed limited
adapter-level production-default runs, but `SYS_restart_syscall` is still
missing from migration rules, and v55.0 is rejected for this fix due to
`SIGSYS` on syscall 219. No pin move is authorized by those runs. See
[`migration-tls-seccomp-fix-feasibility-1246.md`](../evidence/migration-tls-seccomp-fix-feasibility-1246.md)
and [`docs/specs/adr/056-migration-memory-stream-tls.md`](../specs/adr/056-migration-memory-stream-tls.md).

### L6a — six-leg requalification campaign (evidence-only)

- Resolve or explicitly disposition the `SYS_restart_syscall` migration-rule
  gap before selecting v54.2 (reproduce destination freeze/resume rotation
  repeatedly and/or coordinate an upstream rule fix; choose a later candidate
  if available). Do not accept three clean runs as proof of closure.
- Execute the full `#448` D6-(b) re-qualification pattern for the chosen
  candidate in an exclusive lab under a new versioned evidence directory
  (for example `docs/evidence/vmm-requalification/v54.2/`): six legs (anchor,
  serial re-check, M4.3 lifecycle, M4.6 migration, smokes, security regression),
  advisory/CVE re-check, exact binary digest/version, commands/logs/markers,
  and explicit non-claims. Follow
  [`docs/evidence/vmm-requalification/v53.0/README.md`](../evidence/vmm-requalification/v53.0/README.md).
- If any leg fails, do not move the pin; record the failure and choose another
  candidate/keep v53.0 with advisory status visible.

### L6b — conditional atomic pin move and production-default TLS qualification

Only after all six legs pass:

- Atomically update every affected class-(i) pin/checksum/reference per #448
  D6-(b) ("Pin-move mechanics"): `Dockerfile` ARGs, `scripts/install.sh` pin +
  digest checks, `scripts/quick-install.sh`,
  `scripts/integration/qual/env-preflight.sh`,
  `scripts/integration/kvm-smoke.sh`,
  `scripts/integration/qual/m4.3-lifecycle.sh` header,
  `tests/scripts/qual-harness-invariants.sh`, release/package checksum inputs,
  `docs/DEPLOYMENT-ARCHITECTURE.md` §3/§7/D6 rows and §9 CVE disclosure,
  `docs/release/self-hosted-runner-requirements.md`, `docs/DEPLOYMENT.md`
  snippet, both ops reference specs
  ([`cloud-hypervisor-reference.md`](../specs/ops/cloud-hypervisor-reference.md)
  and [`ch-remote-reference.md`](../specs/ops/ch-remote-reference.md)),
  qualification/labs/acceptance tuples, and tests/comments binding behavior to
  v53.0 semantics where changed. Preserve frozen historical evidence and the
  D6 option-(a) history; add a new resolution line, and remove the §9 CVE
  disclosure only when the new qualified tuple closes the exposure. Update
  ADR-056 §12 assumption 7 truthfully.
- Keep the default-seccomp launch guard test proving production args do not
  pass weakened seccomp modes and the chosen binary includes the required
  migration-worker TLS file-access rules.
- Re-run production-default live TLS migration qualification for
  `shared_storage_memory` and pause-first `local_precopy` `tcp:` paths,
  packet-capture TLS/no-plaintext guest canary, mismatched-CA handshake with
  source Running/resumable and attributable diagnostics, rotation/prune during
  transfer, cleanup/orphan sweep, unchanged `unix:`, and live CP-orchestrated
  preflight/journal/rotation/CSR ordering, plus remaining ADR-056 §11/§12
  refusal-matrix items where the lab supports them. Record gaps honestly and
  keep `#1246` open until production-default criteria pass.
  - **2026-12-31 scope note (approved and effective 2026-12-31):** the
    [approved issue #1399 disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)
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
    historical/current acceptance text above is preserved as of its date and does
    not rewrite historical evidence; `unix:` unchanged is satisfied by existing
    automated/legacy regression evidence, not a Core-managed full-stack leg.
- No migration expected; high-risk disclosure (mTLS/authz, migration path,
  security pin). No capability/token or migration-qualification claim beyond
  the evidence actually recorded. `--seccomp false/log/errno` remains forbidden.

## 12. Lane L7 — `#1213` stopped-VM ISO media and boot-order implementation (P1)

### Approved decisions

The seven maintainer decisions recorded 2026-12-27 govern this lane:
node-local media-root allowlist; admin-only media registration with owners
attaching approved media; API/UI naming “ISO media (read-only disk)” with no
ATAPI/CD-ROM/eject claim; routes `POST /v1/vms/iso-media/attach`,
`POST /v1/vms/iso-media/detach`, `POST /v1/vms/boot-order`; CLI
`chvctl vm iso attach/detach` and `chvctl vm boot-order ...`; reject
`read_only=false`; boot order restricted to storage/media attachment ids (no
network/PXE), direct-kernel rejects non-empty boot order; default-false tokens
`iso-media-attach` and `boot-order-ordering`; stopped-VM editing only;
create-time parity and cloud-init edit deferred; reserve Core `0020`/CP `0116`.

### Scope

1. **Plan/contract update:** update
   [`2026-12-24-1213-iso-cdrom-boot-order-plan.md`](2026-12-24-1213-iso-cdrom-boot-order-plan.md)
   to the recorded decisions and current heads, confirm one Core migration and
   one CP migration suffice, and record the reservation in the phase-D table
   before opening implementation PRs.
2. **Core model/schema and operation journal:** additive read-only media
   attachment model/keyed media registration within the configured allowlist,
   operation kind for attach/detach/boot-order with idempotency/fingerprint
   semantics, Core `0020` migration for operation-kind `CHECK` expansion and
   `attachments.kind='media'` indexes, pinned in immutable migration fixture.
   Preserve existing storage/network behavior and row-order guarantees.
3. **CP schema/desired state and proto:** CP `0116` additive desired-state
   carrier for media attachment and boot order; additive proto only, regenerate
   `gen/rust` via workspace build and run proto checks. No legacy-authored
   feature; core-managed only.
4. **Agent/hypervisor execution:** stopped-VM attach/detach as a read-only raw
   disk on pinned CH v53.0, no ATAPI/CD-ROM/eject semantics; reject
   `read_only=false`; enforce media-root allowlist/admin registration and
   owner attach authorization; direct-kernel rejects non-empty boot order;
   boot order is a firmware-boot ordering hint only, not a guest guarantee.
   Detach never deletes operator-owned media files.
5. **BFF/CLI/UI:** implement the approved routes and CLI commands, truthful
   naming, expected-generation/capability/stopped-state/firmware checks,
   audit, replay/idempotency, and UI controls gated by capability/token and
   boot mode. Tokens `iso-media-attach`/`boot-order-ordering` remain
   default-false and unadvertised; absent tokens refuse typed before side
   effects. Migrate no existing media descriptors destructively; preserve
   existing VM payload bytes for VMs without media/boot-order fields.
6. **Tests and qualification:** unit/integration coverage for validation,
   allowlist/path traversal/symlink refusal, admin-only registration, owner
   authorization, read-only rejection, direct-kernel boot-order refusal,
   storage-only eligibility, expected-generation/CAS, idempotent replay,
   restart persistence, migration preservation/refusal, and capability gates;
   nested-KVM qualification for firmware boot-order behavior and ISO attach/
   detach before any token advertisement/enablement. `#1213` stays open until
   governed qualification is linked. High-risk disclosure (host-file exposure
   via allowlisted media, lifecycle/config change).

## 13. Lane L8 — `#1208` streamed image upload implementation (P1)

### Approved decisions

D1–D8 recorded 2026-12-27 govern this lane: client-streaming path BFF -> CP
`MutationService` -> agent `ImageService.ImportImage` -> stord
`StorageService.ImportImage`; require `node_id`, persist it with the image, and
reject VM/template creation when the uploaded image’s node differs from the
selected placement node; node-local
`<stord runtime_dir>/images/<image_id>.qcow2` with absolute path as
`source_url` and local backend only; always require `expected_size_bytes`,
always compute SHA-256, optional `expected_sha256`, enforce qcow2 magic/exact
size and delete temp on mismatch; cluster-scoped images, 100 GiB per-request
cap, configurable global budget, node headroom, in-flight reservations, no CP
migration v1; replace legacy local tab with real upload while keeping JSON
`/v1/images/import` for remote URLs/source-path admin registration and
`chvctl` compatibility, labelled as advanced/admin registration; additive
`ImageService` in `control-plane-node.proto` and stord `ImportImage`
RPC/messages appended to `chv-stord-api.proto`, old nodes `UNIMPLEMENTED` ->
`FEATURE_UNAVAILABLE`/501; minimal safe delete/reclaim refusing referenced
images, idempotent stord delete with durable operation/claim, budget update,
truthful terminal status.

### Scope

1. **Plan/contract update:** update
   [`2026-12-24-1208-image-upload-design.md`](2026-12-24-1208-image-upload-design.md)
   and produce a bounded implementation plan aligned with current heads,
   routes, proto tags, cancellation/backpressure/timeouts, and test/evidence
   gates. Confirm no Core/CP SQL migration is required; if one becomes
   unavoidable, follow §5's next-free-slot rule instead of touching L7 slots.
2. **Proto and stord:** add additive client-streaming `ImageService`/`ImportImage`
   contracts, regenerate via workspace build and run `buf` checks. Implement
   stord streaming receive with bounded chunk protocol/backpressure,
   cancellation and idle/progress timeouts, qcow2 magic and exact expected
   size/SHA-256 verification, temp-file cleanup on mismatch/cancel/error, atomic
   final publish under `<stord runtime_dir>/images/<image_id>.qcow2`, durable
   idempotent operation/claim and replay, node-local backend refusal for
   non-local backends, and minimal safe delete/reclaim with reference checks
   and truthful terminal status. Never derive paths from client filenames.
3. **Agent and CP:** agent service registration and streaming relay with node
   identity/target checks; CP mutation adapter requiring `node_id`, image
   metadata persistence (size, digest, node, backend runtime path), cluster-
   scoped ownership, per-request cap, configurable global budget, node disk
   headroom, in-flight reservations, upload node/backend mismatch refusal, and
   D2 placement enforcement that rejects VM and template creation when the
   uploaded image node differs from the selected placement node, plus old-agent
   `UNIMPLEMENTED` -> typed 501. No direct BFF-to-stord socket.
4. **BFF and UI:** additive authenticated multipart streaming
   `POST /v1/images/upload` with CSRF/authz/audit, progress/cancel/idle
   timeouts, error/response mapping, and node selection/preselect-if-one.
   Replace the legacy local-tab fake-path registration with real upload and
   truthful progress/errors; keep JSON `POST /v1/images/import` for remote
   URLs/source-path admin registration and `chvctl` compatibility, labelled as
   advanced/admin registration rather than upload. Implement minimal UI/API
   delete/reclaim surfacing truthful outcomes and refusal when referenced.
5. **Tests and evidence:** proto/message validation, chunk protocol violations,
   unsafe ids/traversal, oversized/zero/unknown size, qcow2 magic/exact-size and
   SHA-256 mismatch cleanup, optional digest mismatch cleanup, cancel/abort
   cleanup, duplicate/replay idempotence, non-local backend refusal, D2
   VM/template creation placement-mismatch refusal, budget/headroom/in-flight
   accounting, old-node 501, JSON `POST /v1/images/import` `chvctl`/remote-admin
   compatibility, reference-protected delete, stord delete idempotence/restart
   convergence, and BFF/UI behavior. Run frontend build for UI changes. Link
   bounded full-stack upload/delete/refusal evidence before claiming feature
   readiness; keep `#1208` open until evidence exists. High-risk disclosure
   (streaming data path, storage budget/quotas, delete/reclaim).

## 14. Lane L9 — maintainer decision checkpoints and conditional `#1204` B4.1 (blocked)

No implementation starts in Wave 8 for `#1204` or `#974` without new rulings.

- **`#1204` B4.1:** the planning note remains accurate; the B4 plan §9 rulings
  that block B4.1 merge are still open (B4.1 planning note §6 rows):
  - row 1 / B4 plan §9 item 1 — canonical zero-headroom, exact JSON casing,
    and whether `virtio-mem` is parse-only or rejected until qualification;
  - row 2 / item 2 — old-agent fencing without a public token;
  - row 6 / item 6 — migration/snapshot preserve-versus-refuse scope.
  B4 plan §9 items 3 and 4 apply before B4.2/B4.4, item 5 before
  enablement/admission policy, and item 7 only if a migration is proven
  necessary. Request/record maintainer rulings in the issue/plan; if all
  merge-blocking rulings are recorded, a separate reviewed B4.1 implementation
  plan/lane may be opened (JSON/events-first, no migration expected, no token
  enablement, no live hotplug claim). Do not implement reservation fields
  ahead of rulings, and do not expand `#1050` row 7 or advertise live compute.
- **`#974`:** still blocked on Option A (standard `DeleteVolume` tombstone)
  versus Option B (hard delete) plus approval of narrow boot-kind
  `DeleteVolume` authority for Core-managed/legacy behavior. Request/record the
  ruling; no code before it. Preserve #792 detach-and-retain for materialised
  volumes.
- Both lanes are docs/decision-only; no code, migration, token, or release
  change. Documentation/link checks and independent review to `NO FINDINGS`.

## 15. Deferred / not Wave 8 lanes

- Design-first epics/backlog: `#186` (VMware), `#865` (E03), `#866` (E04),
  `#869` (E07), `#870` (E08), `#871` (E09 live migration), `#872` (E10),
  `#873` (E11), `#875` (E13), `#1112` (E14), `#1255` (VFIO), `#1257`
  (virtio-fs), `#1260` (advanced device backends), `#1261` (SEV-SNP),
  `#1262` (post-v53 features).
- Post-stable: `#1024` (YAML parser), `#1028` (dedicated stord user).
- Refactor/backlog: `#1051` (module split) — not started while defect fixes and
  shared-file lanes are active.
- Tracking epics `#1193`, `#1244`, `#1050` stay open; no issue closure or
  retirement claim follows from Wave 8 planning.
- `#1050` remains OPEN/NO-GO; rows 5/6 and 16 remain open. Closure of rows 5/6
  depends on P7-5/P7-6/P7-7 Core-managed migration/re-home lab qualification
  and L6 TLS evidence, with row 6 also requiring operator enablement/runbook
  disposition and the remaining removal-gate decision; row 16 depends on L2/L4
  plus separate O4 token/UI/CLI enablement decisions.

## 16. Validation and completion gates

- **Implementation lanes (L2, L3, L7, L8, and any conditional L9 B4.1):**
  targeted `cargo check`/tests and `cargo clippy -p <packages> --all-targets --
  -D warnings` first, then required repository gates before declaration:
  `cargo nextest run --workspace --no-fail-fast`,
  `cargo test --workspace --doc`, workspace clippy/build, `cargo fmt --all`,
  and relevant docs checks. L7/L8 also require UI build (`cd ui && npm run
  build`) and proto regeneration/`buf` checks; L7 requires migration
  immutability tests and pinned new migrations. High-risk disclosure and
  independent read-only review to `NO FINDINGS` are mandatory. Signed commits;
  `Refs #<issue>` only.
- **Evidence lanes (L1, L4, L5, L6a/L6b):** release-profile nested-KVM
  harness archived outside the repo under `/tmp/opencode/qual-*` per convention;
  ignored temporary test files removed before commit; exact commit, host/kernel,
  artifact/binary hashes, commands, durations, markers, logs, DB/artifact
  hashes, and pass/fail outcomes recorded. No host-side workarounds or diagnostic
  build flags may be presented as qualification. Run
  `scripts/check-docs-links.py`/`make docs-check`; independent read-only review
  to `NO FINDINGS`; signed commits with `Refs #<issue>` and no closing keyword.
  If a live run exposes a product defect, stop and split a disclosed fix.
- **Docs/decision lane (L9):** documentation/link checks and independent review;
  no code or migration.
- **Global completion truth:** do not close `#1246`, `#1253`, `#1203`,
  `#1256`, `#1204`, `#1208`, `#1213`, or `#974` until their acceptance criteria
  and governing evidence/rulings are met. Do not enable tokens, change
  `docs/release/status.yaml`, tag releases, or claim a qualification/release
  status from this planning document or partial lane output.

## 17. Explicit non-claims

- This document is planning and analysis only. It changes no product code,
  proto/generated Rust, migration, capability advertisement/enablement, issue
  state, release branch/tag, or support/qualification status.
- It records existing maintainer decisions for `#1208` and `#1213` accurately
  but does not claim that either feature exists, is qualified, or is enabled;
  no code has started at baseline.
- It makes no `#1246` pin move or encryption/migration qualification claim;
  v54.2 remains an unqualified candidate and v53.0 remains the pinned binary
  with its recorded advisory exposure until L6 completes.
- It makes no direct-kernel snapshot/restore or migration qualification claim
  for `#1253`; Wave 7 fixes are code changes only until L1 evidence passes.
- It makes no full-stack online resize/attach qualification or O3/O4/token
  claim for `#1203`; Wave 7 defects are unfixed at baseline and await L2/L4.
- It makes no full slice-2 hugepage qualification, 1 GiB, cross-node migration,
  guest-health, or slices 3/4 claim for `#1256`; `hugepage-accounting` remains
  fail-closed gating only.
- It makes no B4.1/live CPU-memory implementation, old-agent fence, migration,
  or enablement claim for `#1204`; rulings remain outstanding.
- It makes no `#974` reclamation ruling or implementation claim.
- It makes no `#1050` legacy-authority retirement claim and no claim that any
  legacy-only path has been removed.
- Release truth remains stable `v0.3.0`, candidate `v0.4.0-rc.23`, Stage C
  window open (earliest close 2027-01-08), `qualified: false`.
