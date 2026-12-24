# Open Issues Parallel Batch Plan

**Status:** proposed execution plan (2026-12-24). Planning only; this document
does not change product code, runtime state, release status, tags, or
qualification evidence.

**Baseline:** `origin/main` at
`f1cd078a7fae5f4d832e2e2d3bd08f8965b4ed17` (`Merge pull request #1236 ...`),
worktree `/root/chv-open-issues-plan` on branch
`docs/open-issues-parallel-batch-plan`.

**In-flight work to avoid:** P7-5 and P7-6 from
`docs/plans/2026-12-24-day2-phase-d-migration-rehome-plan.md`:

- P7-5 touches `proto/control-plane-node.proto`, `cellhv-core-*`,
  `chv-agent-core`, `chv-agent-runtime-ch`, and CP
  store/service/lifecycle/migration/orchestrator/node-client surfaces. It
  reserves Core migration `0018` and CP migration `0108`.
- P7-6 touches CP `lifecycle.rs`, CP store, new `node_rehome.rs`, and
  BFF/CLI/UI node/maintenance surfaces only if required. It reserves CP
  migration `0109` (Core `0019` only if genuinely needed).
- Current merged migration heads are Core `0017` and CP `0107`. No ready lane
  in this batch adds or edits a migration or proto file.

**Sources checked:** open issue bodies for `#1201`-`#1213`, `#974`, `#1024`,
`#1028`, `#1050`, `#1051`, `#1193` and the open epics; current UI/BFF/stord
code; `docs/plans/2026-12-24-day2-phase-d-migration-rehome-plan.md`;
`docs/specs/adr/048-webui-navigation-revised.md`; and
`docs/specs/spec/webui-information-architecture.md`. Issue bodies reference
`docs/plans/2026-12-22-vm-day2-operations-and-ergonomics-plan.md`, which is
absent from this worktree; this plan uses the issue bodies plus the actual
code and specs rather than inventing that plan's contents.

## 1. Batch summary

Three UI-only lanes are ready now and can run in parallel. They have disjoint
file ownership and require no BFF, proto, Core/CP, stord, or migration work.

| Lane | Issue | Scope | Branch | Worktree | PR base |
|---|---|---|---|---|---|
| L1 | `#1212` | Restore `/templates` route rendering the existing template UI | `feat/1212-templates-route` | `/root/chv-1212-templates-route` | `main` (no stacking) |
| L2 | `#1211` | UI-only bulk delete, pause-first migrate, and snapshot using existing BFF endpoints | `feat/1211-bulk-vm-actions` | `/root/chv-1211-bulk-vm-actions` | `main` (no stacking) |
| L3 | `#1207` | Serial-console paste and fullscreen only; VGA and Ctrl-Alt-Del remain deferred | `feat/1207-serial-console-ergonomics` | `/root/chv-1207-serial-console-ergonomics` | `main` (no stacking) |

There is no ready BFF/stord/image or packaging/docs product lane in this
batch: `#1208` lacks a stord upload contract, `#1209` conflicts with the
truthful storage model, and the packaging/dependency issues are explicitly
deferred past v0.4.0. Details are in §6.

## 2. Shared execution rules

These apply to every ready lane.

- **No P7-5/P7-6 overlap.** Do not edit the P7-5/P7-6 files listed above or
  any Core/CP migration, proto, or runtime/agent file.
- **Fresh branches, no stacking.** Create each worktree from current
  `origin/main`; open each PR against `main`. Do not base a lane on P7-5,
  P7-6, or another lane. If `main` advances, rebase before opening or updating
  the PR.
- **Disjoint ownership.** Each lane edits only its owned files in §3-§5. If a
  lane unexpectedly needs a shared file (for example
  `ui/src/lib/shell/app-shell.ts`) or another lane's file, stop and coordinate
  instead of widening scope.
- **No shared-file or lockfile conflicts.** No lane edits `CHANGELOG.md`,
  `Cargo.lock`, or `ui/package-lock.json`. The orchestrator adds one
  consolidated `CHANGELOG.md` entry after the lanes merge; dependency changes
  are out of scope.
- **UI-only constraints.** All BFF mutations go through `mutateWithRefresh()`;
  do not call `refreshAll()` or `invalidatePattern()` directly from page
  components. Keep new/extracted Svelte components at or below 300 lines and
  never grow a legacy size-guard baseline.
- **Truthful non-claims.** This batch adds no capabilities, no HA/failover,
  no live-migration capability, no graphical VGA console, no storage-pool or
  datastore entity, no image-upload capability, and no qualification claim.
  Do not mutate `v0.4.0-rc.23`, cut a release/tag, or commit to `main`.
- **PR hygiene.** Use `Refs #N` only; do not use closing keywords. State
  explicitly when a PR is a partial slice that leaves the issue open. Include
  the high-risk disclosure below where applicable and record exact validation
  commands/results.
- **High-risk disclosure.** Bulk delete (`#1211`) is a data-loss UI surface
  and bulk migrate (`#1211`) drives lifecycle mutations; the PR body must
  disclose the user confirmation/preflight/role gating and state that BFF/Core
  remain the authority, with links to the tests/evidence. No lane adds auth,
  privilege, isolation, or migration authority.
- **Review gate.** Before opening/updating each PR, review the diff against its
  base for correctness, authority boundaries, truthfulness, bounded
  concurrency, failure handling, test quality, and scope. Fix findings and
  re-review until no findings remain.

## 3. Lane L1 — Restore `/templates` route (`#1212`)

**Goal:** `/templates` renders the existing template management UI instead of
redirecting to `/images`, so direct links and the `Open Templates` link from
`TemplateCloudInitSection` reach templates.

**Branch/base:** `feat/1212-templates-route` -> `main`; worktree
`/root/chv-1212-templates-route`.

**Owned files (expected):**

- `ui/src/routes/templates/+page.ts` — replace the 307 redirect with a
  non-redirecting load (or remove the file if no load is needed).
- `ui/src/routes/wiring-smoke.test.ts` — keep the `/storage` redirect
  assertion; replace the `/templates` redirect assertion with a test that the
  route load resolves without redirecting (or otherwise verifies the route is
  reachable).
- Optional route test under `ui/src/routes/templates/` if needed.

Do not change `ui/src/routes/templates/+page.svelte` unless the restore is
blocked; if it must change, extract a helper/component so it stays within the
size guard and does not grow the legacy baseline. Keep the existing
`ui/src/lib/shell/app-shell.ts` `/templates` compatibility alias and its
`app-shell.test.ts` expectation unchanged; the template page already reuses
the Images page definition.

**BFF/contracts/migrations:** none. Existing template APIs in
`ui/src/lib/api/client.ts` are unchanged.

**Tests:**

- `wiring-smoke.test.ts`: `/storage` still redirects to `/volumes`; `/templates`
  does not redirect and resolves to a normal load result.
- Existing template component tests (`TemplatesTable.test.ts`,
  `CreateVMTemplateModal.test.ts`) continue to pass.

**Validation:** targeted UI tests above, then the full gates in §7.

**Risks/rollback:** the route was hidden since before the current UI; restoring
it may expose existing template UI/API issues. Do not expand into template API
or BFF changes in this lane — report blockers instead. Rollback is a UI-only
revert of the route/test change; it restores the old redirect and has no data
or schema effects.

## 4. Lane L2 — Bulk delete, migrate, and snapshot (`#1211`)

**Goal:** extend the existing page-scoped, bounded bulk instance workbench from
start/shutdown to delete, pause-first migrate, and snapshot, reusing existing
BFF endpoints with no CP/BFF/proto/migration changes.

**Branch/base:** `feat/1211-bulk-vm-actions` -> `main`; worktree
`/root/chv-1211-bulk-vm-actions`.

**Owned files (expected):**

- `ui/src/lib/webui/vm-bulk-actions.ts` and `vm-bulk-actions.test.ts`
- `ui/src/lib/webui/vm-bulk-controller.svelte.ts` and
  `vm-bulk-controller.test.ts`
- `ui/src/lib/webui/vm-bulk-workbench.svelte.ts`
- `ui/src/lib/components/vms/BulkInstanceActionBar.svelte`
- `ui/src/lib/components/vms/BulkInstanceActionDialog.svelte`
- `ui/src/lib/components/vms/BulkVmResults.svelte`
- `ui/src/lib/components/vms/InstancesBulkPanel.svelte`
- `ui/src/lib/components/vms/BulkInstanceActions.test.ts`
- New focused bulk dialog/helper/test files under
  `ui/src/lib/components/vms/` and `ui/src/lib/webui/` if extraction is needed
  to keep components at or below 300 lines.
- `ui/src/routes/vms/+page.svelte` only if the workbench requires a wiring
  change; no other lane owns it.

Do not edit CP lifecycle/migration/operation files, BFF handlers, proto files,
or migration SQL. Do not edit the BFF client functions; reuse them.

**Existing endpoints to reuse:**

- Bulk delete: `deleteVm({ vm_id, requested_by: 'webui' })` ->
  `POST /v1/vms/delete`.
- Bulk migrate: `mutateVm({ vm_id, action: 'migrate', force: false,
  target_node_id, pause_first: true })` -> `POST /v1/vms/mutate`; load target
  choices with existing `listNodes`/node BFF data. Never send live migration,
  never fall back to another target node, and skip VMs already on the selected
  target node.
- Bulk snapshot: `createSnapshot({ vm_id, name })` ->
  `POST /v1/vms/snapshots/create`; require one explicit non-empty snapshot
  name per bulk run. Do not invent per-VM suffixes, descriptions, or
  includes-memory behavior.

**Required behavior:**

- Preserve the existing explicit visible-page selection, bounded concurrency
  (3 workers), stop-queued-only semantics, retry-only-deliberate-rejected
  semantics, operational outcome tracking, and truthful pending/failed/mixed
  summaries for start/shutdown.
- Use `resolveInstanceActions`/shared role rules for preflight where the
  action exists. Delete and migrate require operator/admin confirmation; migrate
  is always stop-the-world (`pause_first: true`) and disabled when no eligible
  target node is selected or node loading fails. Snapshot requires an explicit
  name and role/manage permission; show truthful warnings that a snapshot is
  not available until its task completes and that running snapshots may not
  be crash-consistent.
- Every target mutation goes through `mutateWithRefresh()` with the existing
  operation context and `vms:` refresh patterns; failed/rejected per-target
  outcomes must be shown individually and never reported as complete.
- Keep `BulkInstanceActionBar`/dialogs accessible and disable duplicate
  submissions while a run is active.

**Tests:**

- Pure preflight/metadata tests for delete, migrate, snapshot, role/viewer
  gating, target-node skip rules, no-target refusal, and snapshot-name
  validation.
- Controller tests asserting exact payloads: delete uses `deleteVm`; migrate
  sends the selected target and `pause_first: true`; snapshot sends the shared
  name; bounded concurrency; stop/retry; per-target failures and outcome
  mapping; no direct refresh calls.
- Component tests for new action buttons/dialogs, confirmations, warnings,
  node-load failure, and disabled states.

**Validation:** targeted UI tests above, then the full gates in §7.

**Risks/rollback:** the UI triggers irreversible deletion and lifecycle
migration work even though BFF/Core enforce authority; wrong preflight or
duplicate submission is the main risk. Confirmation, explicit target/name,
bounded workers, and per-target outcomes mitigate it. Rollback is a UI-only
revert; it does not undo VM operations already accepted by the backend and
introduces no schema/data migration.

## 5. Lane L3 — Serial console paste and fullscreen subset (`#1207`)

**Goal:** add two browser-side serial-console ergonomics: paste from the
clipboard and fullscreen toggle. This is an explicit partial slice; `#1207`
stays open for graphical VGA and Ctrl-Alt-Del.

**Branch/base:** `feat/1207-serial-console-ergonomics` -> `main`; worktree
`/root/chv-1207-serial-console-ergonomics`.

**Owned files (expected):**

- `ui/src/lib/components/vms/VmConsole.svelte`
- `ui/src/lib/components/vms/VmConsoleToolbar.svelte`
- `ui/src/lib/components/vms/console-session.svelte.ts`
- `ui/src/lib/components/vms/VmConsoleTab.svelte` only if required for the
  fullscreen wrapper.
- New focused console tests under `ui/src/lib/components/vms/`.

**Out of scope (explicitly deferred, do not claim):**

- Graphical/VGA console: current `console_mode` has no VGA path and the console
  server is serial-only; this needs a separate architecture/proto/runtime/UI
  plan.
- Ctrl-Alt-Del: there is no serial-console key equivalent or exposed BFF/UI
  guest power-button contract; do not fake it or add an endpoint in this lane.

**Required behavior:**

- Paste: add a user-triggered toolbar action using the Clipboard API; route
  pasted text through the existing terminal input/session path to the active
  serial WebSocket only when connected, preserving bracketed-paste behavior.
  Handle denied/unavailable clipboard permissions with a visible non-destructive
  message; never auto-paste or log clipboard contents.
- Fullscreen: toggle the Fullscreen API on the console wrapper, handle
  `fullscreenchange`/failure, and refit xterm after entering/exiting
  fullscreen. Preserve the active connection and short-lived ticket handling;
  no page navigation or reauthentication changes.
- Keep copy/download/disconnect/reconnect behavior unchanged.
- Existing console connection, origin validation, token refresh, and
  reconnect semantics must remain intact.

**Tests:**

- Session/component tests for paste through terminal input when connected,
  disconnected/no-op behavior, clipboard denial; fullscreen request/exit and
  refit; toolbar button labels/disabled states; no SSR crash from browser
  globals. Keep new components within the size guard.

**Validation:** targeted UI tests above, then the full gates in §7.

**Risks/rollback:** clipboard and Fullscreen APIs vary by browser/permissions;
failures must be visible and non-fatal. Pasting guest input is user-initiated
only and adds no auth bypass. Rollback is a UI-only revert with no backend or
data changes.

## 6. Deferred, conditional, and non-code issues

| Issue | Status | Reason / prerequisite |
|---|---|---|
| `#1209` storage-pool/datastore view | Deferred pending maintainer/architecture ruling | The `storage_pools` catalog was removed as fiction (`0058_drop_storage_pools.sql`; `#514`); ADR-048 and the WebUI IA explicitly keep `/storage` as a `/volumes` redirect and say a volume is not a storage pool. The truthful inventory already lives on `/volumes` (plus node `storage_classes` and volume detail `storage_class`). Any future "backend-class summary" would need a spec update and probably an additive list field; do not start unless maintainers accept that narrower scope or close/defer the issue. |
| `#1208` real image upload to stord | Deferred; design required | BFF `import_image` only inserts metadata; the local tab registers a `file:///var/lib/chv/images/...` path and tells the operator to copy manually. `proto/node/chv-stord-api.proto` has no image upload/import RPC and the BFF has no stord upload client/route. Real streamed upload with checksum needs a designed proto/stord/BFF contract, streaming/atomic placement, authz/quota, cleanup, and failure semantics. Not parallel-safe as a small UI/BFF lane; do not claim upload. |
| `#1213` ISO/CD-ROM attach and boot-order edit | Deferred | Requires Core/proto/runtime changes and overlaps P7-5's Core/runtime/proto surface. |
| `#1210` maintenance window actions | Deferred | Overlaps P7-6's CP lifecycle/node/maintenance and BFF/UI node/maintenance surfaces; wait for P7-6 outcome. |
| `#1204` live CPU/memory implementation | Deferred | Needs its own bounded plan from ADR-052 and overlaps Core/CP lifecycle authority. |
| `#974` never-materialised boot-row cleanup | Deferred | Requires product/data-protection decision and overlaps CP operations/store surfaces. |
| `#1028` dedicated `chv-stord` user | Deferred | Explicitly post-v0.4.0 packaging/permission contract work. |
| `#1024` YAML parser migration | Deferred | Explicitly post-v0.4.0 dependency work; no lockfile work in this batch. |
| `#1205` C1b CLI issue body | Issue hygiene only | C1b (`vm nic` verbs and `vm disk resize`) merged in PR `#1230` (`540ed3be`); the issue body/comment still says pending. Maintainer/orchestrator should verify coverage and update/close the issue; no product code lane. |
| `#1051` split oversized modules | Deferred | Touches orchestrator/agent_server/process/core-store modules overlapping P7-5/P7-6; schedule after those land. |
| `#1050` legacy lifecycle retirement | Open / NO-GO | No retirement claim or implementation lane in this batch; preserve current authority invariants. |
| `#1201`, `#1202`, `#1203` | No new lane; verify closeout/qualification | Merged slices exist (for example PRs `#1224`, `#1227`, `#1226`), while remaining online/hot-plug or qualification pieces remain gated. Do not reimplement; maintainers should reconcile issue state and any O3/O4 evidence separately. |
| Epics (`#1193`, `#1112`, `#480`, `#186`, etc.) | Deferred | Qualification, human-evidence, or architecture/HA work; not parallel-safe implementation in this batch. |
| `v0.4.0-rc.23` Stage C | Time-gated observation only | Continue observation with no release, tag, or host mutation. |

## 7. Sequencing, conflict avoidance, and validation

**Parallel sequencing:** L1, L2, and L3 have disjoint owned files and can open
in parallel. There is no merge ordering dependency and no stacked PR. The only
shared navigation file (`ui/src/lib/shell/app-shell.ts`) and the BFF/CP/proto/
migration trees are untouched by all ready lanes. If any lane needs to touch a
shared file, pause and replan rather than creating a conflict.

**After merge:** one orchestrator-owned consolidation step (not a parallel
lane) adds the consolidated `CHANGELOG.md` entry and closes/refers to issues
only after each PR is reviewed and merged. No lane commits directly to `main`.

**Per-PR validation ladder:** run targeted checks first, then the full gates
before declaring the PR complete:

```bash
# UI lanes: targeted first
cd ui && npm run test -- <affected test files>
cd ui && npm run check
cd ui && npm run build

# Full repository gates
cargo fmt --all -- --check
cargo build --workspace
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo clippy --workspace -- -D warnings
git diff --check
make docs-check
```

Record exact commands and results in each PR body. No release/packaging gates
are triggered because this batch changes no release, packaging, or version
files. Do not edit generated code or lockfiles.

## 8. Maintainer rulings needed

1. **`#1207` split:** confirm that paste + fullscreen is an acceptable partial
   PR (`Refs #1207`, issue remains open) while VGA and Ctrl-Alt-Del are deferred
   to a separate architecture/proto/runtime plan.
2. **`#1209` scope:** confirm whether `/storage` stays the `/volumes`
   compatibility redirect and `#1209` is deferred/closed, or commission a
   spec-updated truthful backend-class summary rather than a storage-pool
   catalog.
3. **`#1208` ownership:** assign the future stord image-upload contract/design
   (streaming, checksum, atomic placement, authz/quotas, cleanup) before any
   BFF/stord implementation lane.
4. **`#1211` bulk snapshot UX:** confirm the shared explicit snapshot-name
   behavior and that description/includes-memory are intentionally out of
   scope for the bulk slice; confirm the issue can close if delete, migrate
   and snapshot all land.
5. **Issue hygiene:** confirm closeout/reconciliation for `#1205` (C1b merged)
   and the merged/partial Day-2 slices `#1201`-`#1203`; no code is proposed
   here.
