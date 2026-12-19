# Phase 4 — WebUI operational/fleet completion and nested-lab test environment execution

**Status:** execution plan (2026-12-19), recorded before implementation.
Predecessor: [`2026-12-18-phase-3-next-phase-execution-plan.md`](2026-12-18-phase-3-next-phase-execution-plan.md)
and the open-issue audit in
[`2026-12-18-open-issues-audit-and-next-phase-plan.md`](2026-12-18-open-issues-audit-and-next-phase-plan.md).
Baseline recorded before implementation: `origin/main` at
`bf2518f639eafd670462f8cbbc6fe2e9811b78bd`, with the remaining Phase 3 PRs
(#1139 UX10, #1141 UX01, #1142 UX05, #1145 lab evidence) still pending. Since
then #1145 (`dbe1ad5f`) and #1141 (`5347d995`) have landed; #1139 and #1142
remain the close-out gate for dependent Phase 4 branches. This plan makes no
product, runtime, release-branch, tag, or evidence change.

**Execution method:** one worktree/branch per implementation slice, implemented
by a subagent, then reviewed by independent review subagents in loops. Findings
are fixed on the branch, affected checks rerun, and review repeated until
`NO FINDINGS`; only then is the branch pushed and a PR opened. Overlapping UX
branches are rebased and revalidated sequentially. The current host `dev` is the
nested-virtualization test instance; all lab runs remain isolated from the
rc.23 Stage C installation and are **nested-KVM lab evidence only**.

## 1. Scope of this phase

This phase completes the remaining WebUI operational, fleet, depth, and
qualification work packages of epic #1117 (#1124–#1133), followed by the first
Phase 4 isolated test-environment smoke lane on the current nested-virt host.
P4-LAB is deliberately a partial entry smoke, not the expanded #480
failure/fabric/storage/migration matrix, which remains owned by E07/E08/E09/E13
and the audit plan's Track C sequence. It does not expand into the
cluster-implementation epics or legacy-retirement code slices.

| Slice | Branch | Issue | Work | Primary files/area |
|---|---|---|---|---|
| P4-UX07 | `fix/ux07-observation-freshness` | #1124 | Observation freshness and degraded live-update status | live-state/task-stream stores, shell status, summary/list helpers |
| P4-UX08A | `feat/ux08-list-query-contract` | #1125 (backend PR) | Full-dataset authorized filter/sort/pagination contract and cache identity | `crates/chv-webui-bff` VM/host/task list handlers, additive contracts, Rust tests |
| P4-UX08B | `feat/ux08-inventory-pagination` | #1125 (UI PR) | Inventory pager, sort, applied filters, URL state and honest counts | `InventoryTable`, `InventoryListPage`, loaders/pages, shared table helpers |
| P4-UX06 | `feat/ux06-task-tray-detail` | #1126 | Persistent active-task tray and canonical deep-linkable task detail | AppShell, Tasks routes, TaskTimeline, task helpers, architecture-run links |
| P4-UX04 | `feat/ux04-unified-search-commands` | #1127 | One truthful search/command entry point with real form-opening commands | TopCommandBar, CommandPalette, SearchModal, layout, search/keyboard stores |
| P4-UX11 | `feat/ux11-guided-provisioning` | #1128 | Guided, recoverable and technically explicit instance provisioning | CreateVMModal, step/review components, template entry, form helpers |
| P4-UX09 | `feat/ux09-bounded-bulk-actions` | #1129 | Bounded bulk Start/Graceful Shutdown with per-resource outcomes | Instances table/page, selection helpers, bulk controller/action bar |
| P4-UX12 | `feat/ux12-resource-details-relationships` | #1130 | Consistent detail navigation, real relationships and progressive technical depth | shared detail/header/property patterns, host/instance/network pages, inspector |
| P4-UX13 | `feat/ux13-actionable-fleet-triage` | #1131 | Actionable fleet triage ordering, provenance and truthful summaries | Overview page/CSS, dashboard helpers, header/inventory support placement |
| P4-UX14 | `feat/ux14-architecture-designer-guidance` | #1132 | State-aware designer workflow guidance and canonical task/drift links | architecture entry/detail/canvas, findings/plan/apply/drift components |
| P4-UX16 | `test/ux16-operator-evidence` | #1133 | Deterministic workflow qualification harness and truthful evidence report | `ui/tests/e2e`, mock-BFF fixtures, qualification script, `docs/evidence/webui-ux/` |
| P4-LAB | dedicated lab validation worktree | test environment / partial #480 context | First isolated nested-virt Phase 4 smoke lane on the current host after reviewed implementations; not the expanded #480 failure/fabric matrix | isolated lab harness/build, lab-only evidence |

### Explicitly out of scope in this phase

- Legacy retirement slices L2–L7 and closing #1050.
- E07/E08/E09 implementation, E14 implementation, E10/E11/E13, #893,
  #866, #869/#870/#871/#872/#873/#875/#865.
- #974, #1024, #1028, #1059, #1051, #186.
- Editing open issue bodies/metadata beyond PR links/closing references that
  match verified acceptance; human usability claims without real participants.
- Any `release/0.4` change, successor RC, stable tag, rc.23 evidence/tag/asset
  change, host package replacement, or modification of host
  `/etc/chv`, `/var/lib/chv`, or the running rc.23 services.

## 2. Dependency order and integration protocol

Shared shell files (`AppShell`, `TopCommandBar`, `SidebarNav`, live-state,
InventoryTable, route loaders) overlap across UX-B/C slices. Branches may be
implemented in parallel in separate worktrees, but they must not be merged
without rebasing onto current `main` and preserving both change sets.

1. **Baseline gate (Phase 3 close-out):** #1145 and #1141 have landed with
   fresh green CI and post-merge protection verification; finish landing #1139
   and #1142 with the same checks before cutting dependent Phase 4 branches
   (the independent P4-UX08A backend contract may begin once this plan is
   recorded).
2. **Wave 1 — operational foundations (P1):**
   - P4-UX08A backend contract can start first and merge independently.
   - P4-UX07 after UX05 (#1142) lands.
   - P4-UX06 after UX05 (#1142) and UX15 (#1143) land.
   - P4-UX04 after UX01 (#1141), UX03 (#1138), and UX15 (#1143) land.
   - P4-UX11 after UX01 (#1141), UX05 (#1142), UX10 (#1139), and UX15
     (#1143) land.
3. **Wave 2 — UI integration and fleet surfaces:**
   - P4-UX08B after UX08A and UX01 land.
   - P4-UX12 after UX06, UX07, UX10, UX15, and UX01 land.
   - P4-UX13 after UX06, UX07, UX08B, and UX01 land.
   - P4-UX14 after UX06, UX07, UX15, and UX01 land.
   - P4-UX09 after UX08B, UX06, UX10, UX05, and UX15 land.
4. **Wave 3 — qualification and test environment:**
   - P4-UX16 post-change qualification runs after all child branches are
     merged; harness/fixture preparation and baseline task measurements on the
     recorded baseline commit (checked out in an isolated worktree) may be
     captured earlier without claiming post-change results.
   - P4-LAB runs after reviewed/merged Phase 4 implementation state is built
     for the isolated lab; preflight read-only checks may be recorded earlier.
     It is a partial entry smoke only; expanded #480 failure/fabric/storage/
     migration lanes wait for E07/E08/E09/E13.
5. **Merge discipline:** open PRs only after `NO FINDINGS`; require fresh green
   CI on the exact head; merge sequentially; after each UX merge rebase
   remaining overlapping branches onto updated `origin/main`, rerun local
   checks and relevant E2E, force-push with lease, re-review conflict
   resolutions, and restart fresh CI. Direct merges use the documented
   `protect-main` backup/disable/expected-SHA merge/restore/verify cycle and
   must leave normalized protection active.

## 3. Work package definitions and acceptance criteria

Each issue body remains authoritative for its detailed acceptance criteria; the
scopes below bound implementation and proof.

### 3.1 P4-UX07 — observation freshness and degraded live-update status (#1124)

- **Files/areas:** `ui/src/lib/stores/live-state.svelte.ts`,
  `task-stream.svelte.ts`, a small shell status component wired into
  `TopCommandBar`/`AppShell`, VM/host summary and list state helpers,
  monitoring presentation reuse; BFF metadata only if a demonstrated gap exists.
- **Required outcome:** separate last successful fetch, supplied observation
  time/source, stale/unknown state, and stream/poll connection state; define
  freshness thresholds in one documented policy grounded in actual cadence.
  Expose Updating, Live updates unavailable/polling, Data may be stale, Last
  observed, and an accessible refresh action. Retain last-known values with
  stale marking rather than emptying the fleet; never fabricate timestamps or
  let desired Running imply observed Running/guest health. Repeated failures
  retain data with age; recovery updates indicators without duplicate
  polling/stream subscriptions; auth expiry stops unauthorized updates and
  offers the established re-login flow. Do not revoke lifecycle rights from an
  arbitrary freshness threshold.
- **Proof:** fake-clock unit tests for thresholds/store transitions; Playwright
  offline, cached fallback, poll success, stale-agent-observation and recovery
  fixtures; preserve task-stream dedupe and #799 tests; UI check/test/build and
  applicable gates.

### 3.2 P4-UX08A — full-dataset list query contract (#1125 backend PR)

- **Files/areas:** `crates/chv-webui-bff/src/handlers/vms.rs`, `nodes.rs`,
  `tasks.rs`, router/request types and list cache identity; additive
  `proto/webui`/generated client changes only where required and regenerated
  through `cargo build`.
- **Required outcome:** authorized full-dataset filters and stable allowlisted
  sorting applied before `LIMIT/OFFSET`; bind filter values; include the full
  normalized query and ownership scope in cache identity; numeric
  allocation/capacity sorting without lexicographic `8 GB`/`16 GB` errors;
  deliberate rejection/normalization of invalid sort/filter values; task
  filters honest about supported fields. Preserve ownership authorization and
  pagination metadata; do not download all records to the browser.
- **Proof:** Rust SQL/authorization/cache tests with 120+ records, multiple
  pages, mixed capacities, ties across pages, malformed parameters, and
  cross-user/query cache isolation; `cargo check/test/clippy -p
  chv-webui-bff`; proto regeneration/build if contracts change; then workspace
  gates.

### 3.3 P4-UX08B — inventory pager, filtering, sorting and counts (#1125 UI PR)

- **Files/areas:** `InventoryTable.svelte`, `InventoryListPage.svelte`,
  `ui/src/lib/webui/vms-load.ts`, host/instance/task loaders and pages, shared
  pager/filter/sort helpers, `useTableSorting.ts`.
- **Required outcome:** page navigation, result range/total, sort direction and
  `aria-sort`, visible applied-filter chips, reset to page 1 on filter/sort
  change, query state persisted in URLs with back/forward/hard-load support,
  page-scoped counts labelled honestly, and recovery from malformed page
  parameters, empty results and deleting the last row without NaN/underflow.
  Reuse the UX08A contract rather than filtering only the loaded page.
- **Proof:** loader/helper unit tests and Playwright 120-record fixtures for
  page-3 matching, numeric/sticky sorts, URL restoration, accessibility,
  malformed/empty/error states; UI check/test/build and applicable gates.

### 3.4 P4-UX06 — persistent task visibility and diagnostic detail (#1126)

- **Files/areas:** `AppShell.svelte`, new small task-tray/detail components,
  Tasks page/routes, `TaskTimeline.svelte`, tasks client helpers, architecture
  run links that currently emit `/operations/{id}`.
- **Required outcome:** collapsible tray showing active operations, recent
  failures, target links and update status without stealing focus, spamming
  announcements, or consuming workspace; canonical deep-link detail route
  backed by existing `/v1/tasks/get`, preserving compatible legacy links via
  redirects only where serving constraints allow. Show task ID, operation,
  target, actor, timestamps/timezone, duration, recorded code and complete
  selectable/copyable message, related events only when supplied; preserve
  authorization/redaction and never expose internal credentials or raw
  environment dumps in diagnostics; use indeterminate progress when no real
  metric exists; cancellation/retry only for supported backend semantics;
  bound/paginate large histories.
- **Proof:** Playwright navigation across pages, hard loads, failed tasks,
  long diagnostics, tray keyboard/reflow; contract tests for task-get response
  normalization including authorization/redaction and secret/environment-dump
  exclusion; UI check/test/build; Rust tests only if BFF changes.

### 3.5 P4-UX04 — unified truthful search and command entry point (#1127)

- **Files/areas:** `TopCommandBar.svelte`, `CommandPalette.svelte`,
  `SearchModal.svelte`, `ui/src/routes/+layout.svelte`, `search.svelte.ts`,
  `commandPalette.svelte.ts`, `keyboard.svelte.ts`.
- **Required outcome:** one owner for palette state/shortcut registration;
  group actions, pages and actual authorized resources with type, name, stable
  ID and host context; accept Instances/VMs and Hosts/Nodes synonyms; wire
  Create Instance and Create Network commands to their real forms through a
  documented route/query contract while existing list routes keep working
  normally; label search coverage truthfully (loaded-inventory coverage or a
  full-inventory path), never fetch unauthorized resources; Ctrl+K, Meta+K and
  top-bar click each open exactly one palette; Escape/selection restore focus;
  stale/deleted results recover gracefully; bounded recent results cleared and
  scoped on logout/account change; action selection never submits a mutation.
  Add no new permissions, browser-to-node access or client-side credential
  storage, and do not indiscriminately persist customer inventory.
- **Proof:** navigation E2E with real key presses after hydration, resource
  results, Create Instance/Create Network form-opening commands, list-route
  compatibility, restricted-user fixtures, recent-result logout/account scope,
  UX15 focus checks; UI check/test/build.

### 3.6 P4-UX11 — guided recoverable provisioning (#1128)

- **Files/areas:** `CreateVMModal.svelte`, `VmStep1Form.svelte`,
  `VmStep2Form.svelte`, `VmReviewPanel.svelte`, `CreateFromTemplate.svelte`
  and small form helpers.
- **Required outcome:** steps labelled Basics, Guest access, Review;
  prerequisite loading/error/empty states with targeted retry and setup links
  preserving entered values; deliberate visible image/network selection with
  real unattached/unschedulable explanations; presets with editable resources;
  advanced options show inherited/effective values and known consequences
  without unsupported hardware controls; review matches submitted values and
  exposes access, SSH keys, cloud-init, network exposure, resources, storage
  class, placement and overrides; warn on accidental close of unsaved input;
  never persist SSH/cloud-init secrets; hand off one authoritative operation
  reference with truthful pending/terminal feedback and safe retry guidance.
- **Proof:** form/helper tests for validation, defaults, inheritance and
  submitted-review consistency; Playwright healthy creation, missing
  prerequisite, prerequisite retry, auto/pin placement, invalid cloud-init,
  accepted-to-failed operation; preserve BFF placement/storage/vsock tests;
  high-risk create-workflow disclosure; UI and repository gates.

### 3.7 P4-UX09 — bounded bulk instance actions (#1129)

- **Files/areas:** Instances page, `InventoryTable` selection using existing
  `useTableSelection`, reusable action bar and small bounded-concurrency bulk
  controller.
- **Required outcome:** first slice is Start and graceful Shutdown only; exclude
  bulk Delete, force power-off, migration and host drain. Select explicit
  visible resource IDs; distinguish page selection from all-fleet capability
  and clear or precisely scope selection on filter/page changes. Preflight
  availability, show eligible/skipped reasons, use UX10 confirmation policy,
  and send at most one deliberate request per selected eligible resource
  through `mutateWithRefresh`; track acceptance, task IDs, terminal results and
  partial failures per resource; stopping submissions is distinct from
  cancelling accepted work; retry only deliberate eligible failures with
  existing idempotency rules; UI preflight never replaces backend
  authorization.
- **Proof:** selection/controller tests for bounded concurrency and partial
  outcomes; Playwright mixed states, action bar naming/action-count assertions,
  exact outgoing target assertions, paging/filter selection changes, keyboard
  operation and a restricted-user negative fixture proving unauthorized users
  cannot acquire bulk authority; high-risk lifecycle disclosure with linked
  verification; UI/BFF tests and required gates.

### 3.8 P4-UX12 — consistent details, relationships and technical depth (#1130)

- **Files/areas:** shared detail header/tabs/resource-link/property
  presentation, host/instance/network pages, VM summary/support rail, inspector
  and current volume-serving surface; reuse monitoring/console/boot-log.
- **Required outcome:** consistent Summary, Configuration, Monitoring, Tasks,
  Events and related-resource navigation appropriate to each resource while
  retaining deep links/tab state. Summary answers what it is, where it runs,
  desired/actual state, health, active operation and key relationships. Expert
  disclosure is at most one step from the relevant operational section and
  shows stable IDs, backend class, attachments, interface/IP/MAC, placement
  policy, capability/inheritance and recorded failures only when supplied,
  distinguishing allocation from utilization. Relationships are real links and
  IDs are copyable; missing/unavailable data has explanations and never
  invented values or empty green health badges; never infer health from power.
  Provide an accessible inspector/details drawer or full-page path at 1024px
  and 390px and keep Console/Boot log easy to find.
- **Proof:** Playwright relationship links, expert disclosure, copy-ID, tab URL
  restoration, small-screen inspector and console/error states; retain
  observed-state and boot-failure regressions; UI check/test/build and targeted
  BFF tests only if changed.

### 3.9 P4-UX13 — actionable fleet triage (#1131)

- **Files/areas:** `ui/src/routes/+page.svelte`, dashboard CSS and helpers,
  shared `PageHeaderWithAction.svelte`, inventory support-panel placement,
  existing native alerts/monitoring/task surfaces.
- **Required outcome:** default order is urgent incidents/failures, active
  changes, observed health/capacity, then optional topology while preserving
  customizable panels. Default overview immediately exposes failed operations,
  unresolved incidents and degraded live-update/freshness status (from UX07)
  when present. Each attention item links to target, incident/task and a
  supported next investigation/action; group duplicate signals without hiding
  independent incidents. Define provenance and counts globally vs
  filtered/page and desired vs observed and capacity vs allocation/utilization;
  make missing telemetry explicit; label units, sample age where available and
  source; no fake trends or health inferred from desired state. Remove static
  prose/badges only where they consume space without supporting a decision;
  customization cannot permanently obscure critical-state indicators.
- **Proof:** dashboard helper tests for missing telemetry, mixed
  desired/observed states and pressure thresholds; Playwright healthy, empty,
  stale and incident-heavy fixtures asserting failed operations, unresolved
  incidents and degraded update status on the default view, actionable links
  and preference restoration; 1440px and 1024px screenshots/evidence; UI
  check/test/build.

### 3.10 P4-UX14 — architecture designer guidance (#1132)

- **Files/areas:** architecture creation/detail/canvas guidance, validation
  findings, plan review, apply confirmation, drift report and
  detail-controller; shared task links.
- **Required outcome:** present Create/Import → Validate → Fleet check → Plan →
  Review → Apply → Observe drift as a state-aware sequence with a clear next
  action; offer real starters/empty guidance and discoverable canvas,
  inspector and YAML alternatives; findings link affected resource/field with
  plain-language cause, exact diagnostic and safe next step while preserving
  schema/version evidence; review creates/updates/deletes, dependencies,
  warnings and plan expiry; mandatory destructive confirmation and
  stale-plan/failed-plan rejection remain intact; experts can inspect/edit YAML
  and exact technical diagnostics without losing canvas selection/context;
  failed, partial and cancelled runs retain their actual per-operation state;
  runs link to canonical task detail from UX06; distinguish applied desired
  configuration from observed runtime state and actionable drift; drift
  guidance never auto-applies destructive changes. Keep designer placement per
  ADR-037.
- **Proof:** extend existing starter/plan/apply/drift/fleet-check E2E tests;
  keyboard/non-canvas coverage, YAML/diagnostic editing with preserved canvas
  selection/context, failed/partial/cancelled per-operation state,
  expired-plan and warning-confirmation cases; UI check/test/build and
  applicable gates.

### 3.11 P4-UX16 — reproducible operator evidence (#1133)

- **Files/areas:** deterministic workflow tests/fixtures under
  `ui/tests/e2e` and mock-BFF, qualification script/results under
  `docs/evidence/webui-ux/`; no initial CI/release workflow edits.
- **Required outcome:** define novice-infrastructure and expert-operator tasks
  with realistic 120-record fixtures and mixed real
  states/capabilities/roles: find an instance, create from image, explain
  unknown/stale state, diagnose failed operation, inspect
  attachments/placement, migrate with downtime warning, manage selected
  instances, review architecture drift. Replace fixed sleeps with hydration or
  visible-outcome waits; record actual completion, time, errors, navigation
  steps and consequence explanation for baseline and post-change runs,
  separating automated route-click results from human usability. Capture
  screenshots in both themes at supported widths 1440/1280/1024/390px plus
  200% zoom/reflow checks. Prove critical journeys with deterministic
  functional, authorization, keyboard and accessibility checks, including no
  accidental destructive submission. Define the human-study protocol and
  proposed targets (at least three infrastructure users unfamiliar with CHV
  and two experienced operators where available; >=90% unassisted completion
  of common tasks, no accidental destructive submission, correct
  desired/observed/stale-state explanation, finding an instance through one
  search entry, reaching task context in one activation from the tray/resource,
  and reaching technical details in one disclosure). Do not fabricate
  participants, timings, infrastructure outcomes or improvements; human
  evidence and manual screen-reader verification remain explicitly pending
  until actually run. The report names tested commit, fixtures,
  participants/sample limits, failures and unresolved findings; mocked tests
  are not production proof.
- **Proof:** run targeted E2E first, then UI check/unit/E2E/build and
  appropriate repository gates; attach deterministic results, actual
  both-theme width/zoom screenshots (capture commands may supplement them; if a
  required capture cannot be produced, record an explicit blocker), baseline/
  post-change task metrics, and the human-study protocol/targets plus manual
  keyboard/screen-reader verification status with pending where not run. Keep
  #1133/#1117 honest about unmet human qualification.

### 3.12 P4-LAB — first Phase 4 isolated test-environment smoke

After reviewed/merged Phase 4 implementation is available for an isolated
build, run the first Phase 4 nested-virt test-environment smoke lane from a
dedicated lab worktree/subagent on the current host. This lane is a partial
entry smoke only; it does not substitute for #480's expanded failure,
fabric-extension, storage-migration or live-migration scenarios, which stay
with E07/E08/E09/E13 and Track C.

1. **Preflight (read-only):** verify `/dev/kvm`, nested `svm`/`npt`,
   `qemu-system-x86_64`, cloud-hypervisor and image tools, disk/RAM headroom,
   and non-collision of lab networks (`br-lab-*`, `192.168.122.0/24`,
   `192.168.123.0/24`, `10.77.0.0/24`) with host `eth0`/`10.1.199.0/24`.
   Record host rc.23 service activity and `/etc/chv`/`/var/lib/chv` mtimes as
   isolation checks; leave them unchanged.
2. **Environment:** use only `/tmp/opencode/lab` and the lab-only SSH key;
   inspect/reuse existing isolated `node1`/`node2`/`node3` only if safe, or
   provision isolated nodes per `docs/labs/nested-lab.md`; confirm nested KVM
   inside a node and an L3 guest boot under Cloud Hypervisor. Never replace
   host packages or restart host rc.23 services.
3. **Lane:** build the reviewed/merged commit in a local integration worktree
   (short path), transfer/install only into lab nodes, and run the bounded
   entry smoke: control-plane/agent enrollment plus lifecycle
   create/start/stop/delete for the Phase 4 integrated state. Exercise
   network/storage/migration checks only if they are within the reviewed
   Phase 4 scope and actually supported in that build; otherwise record them
   as out-of-lane gaps owned by Track C/E07/E08/E09/E13. Record exact commands,
   commit/build identity, pass/fail/gaps and every unsupported/partial item;
   do not claim rows or capabilities that were not exercised or call this the
   expanded #480 lane.
4. **Evidence boundary:** save lab-only results under `/tmp/opencode/lab` and
   record them in a separate evidence branch/PR after the lane. This is
   nested-KVM lab evidence only; never transfer it to rc.23, stable promotion,
   bare-metal/recovery, HA, multi-host production, or KVM-hardware
   qualification. #1050 remains OPEN/NO-GO and #480 remains open with its
   failure/fabric/storage/migration rows explicitly out of this lane.

## 4. Validation ladder and completion criteria

Use the repository's targeted-then-full ladder; the full gate is required
before merge for each slice. UI work uses Node 22.17+ via the recorded
toolchain path (host system Node 18 is not sufficient).

```bash
# Rust/BFF slice (UX08A)
cargo check -p chv-webui-bff
cargo test -p chv-webui-bff
cargo clippy -p chv-webui-bff --all-targets -- -D warnings
# proto changes, if any:
cargo build --workspace

# UI slices
PATH="/tmp/opencode/node22/bin:$PATH" npm --prefix ui run check
PATH="/tmp/opencode/node22/bin:$PATH" npm --prefix ui test
PATH="/tmp/opencode/node22/bin:$PATH" npm --prefix ui run build
# targeted Playwright/real-BFF cases for the affected slice

# Repository gates before merge
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo build --workspace
git diff --check
make docs-check   # when docs/specs/evidence change
```

Completion for this phase means:

- each P4 slice has a reviewed branch/PR at `NO FINDINGS`, with fresh green CI
  before merge (or a precise documented blocker);
- all automated acceptance criteria for #1124–#1132 are behaviorally tested,
  and #1133's deterministic workflow/evidence deliverable (including
  baseline/post-change metrics, authorization/keyboard/a11y proof, actual
  both-theme width/zoom screenshots or an explicit capture blocker,
  human-study protocol/targets including discoverability targets, and manual
  keyboard/screen-reader verification status) exists with human usability
  honestly reported as pending unless real participants ran it;
- the P4-LAB partial entry-smoke lane has a truthful preflight/test record or
  exact blocker, is kept isolated and labelled lab-only, and does not claim the
  expanded #480 failure/fabric/storage/migration matrix;
- Phase 3 PRs remain accounted for and merged/restored; no change to
  `release/0.4`, rc.23 tags/assets/evidence/status, #1050 OPEN/NO-GO, host
  services/config, or unrelated roadmap work; lab evidence remains isolated
  under `/tmp/opencode/lab`.
