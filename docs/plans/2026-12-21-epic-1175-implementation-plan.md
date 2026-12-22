# Epic #1175 implementation plan: enterprise WebUI

## Purpose and status

This plan turns [epic #1175](https://github.com/o3kio/chv/issues/1175) and its twelve child issues into an implementation sequence with explicit integration gates. It covers UI design, implementation, and qualification. It does not claim the proposed visual targets have been proven with operators.

Reviewed implementation base: 7306dc64fd6c255dc7336016b374c7eec4292344 (2026-12-21), with the epic source document at 2026-12-21-enterprise-webui-design-campaign.md. Implementation work is on branch codex/1175-enterprise-webui, based directly on that commit. This branch is not integrated into main.

This document now records both the planned sequence and execution status. The branch contains a UI-only implementation across the shared design system, shell, inventory/detail/task/provisioning/overview/Architecture Designer surfaces, focused test updates, generated UX16 screenshots, and verified before/after density measurements. It does not change Rust, proto contracts, or backend action authority. GitHub child-issue status is governed by live issue state; this branch must not be interpreted as closing any child issue.

The automated frontend and browser gates pass on this branch, and the compact density contract is measured at 1440×900 and 1280×800 in both themes. The remaining epic gate is human qualification: manual keyboard/screen-reader review and operator sessions coordinated with #1123/#1133. Do not claim #1187 complete until those results are actually recorded.

## Executive analysis

Epic #1175 is a visual and interaction-system program. Its central problem is inconsistent hierarchy: the same kind of resource state, action, metadata, or help is rendered differently across the tree, inventories, detail views, task surfaces, forms, and Architecture Designer. Individual font reductions will not address the excess vertical composition, repeated cards and explanations, or fixed side content that narrow the useful workspace.

The implementation should establish a small set of shared rules first, then migrate product surfaces onto them. The dependency structure in GitHub already expresses this: design contract (#1176), status and help primitives (#1177–#1178), compact controls (#1179), shell (#1180), surface implementations (#1181–#1186), and qualification (#1187). Treat #1187 as an evidence gate; a screenshot set by itself does not prove intuitive use.

The current code has a foundation to build on. ui/src/app.css already defines semantic light/dark roles, CHV type and spacing tokens, and focus styling. ConfirmDialog.svelte, FocusTrap.svelte, and ExpertDisclosure.svelte are useful interaction building blocks. Inventory pagination, sorting, stale indication, task streaming, and mutation/action helpers are already present. The work should consolidate and reuse these paths rather than replace their behavior while changing their presentation.

The largest structural opportunities visible in the reviewed source and campaign evidence are:

| Finding | Evidence in current implementation | Implementation implication |
|---|---|---|
| Inventory content starts too far below the shell | Existing campaign baseline measures the Instances table header at about 350px into a 900px capture. InventoryListPage.svelte renders a page header, metric-card grid, filter card, then a table plus fixed 300px support rail. | Compact the page header and summary/filter hierarchy, give the table the available width, and make secondary context optional. Preserve paging, sorting, stale state, selection and the full query dataset. |
| One-resource detail repeats a fleet visualization | VmDetailSummaryTab.svelte builds one VM into VMMetricsWidget counts, then renders the metric alongside a multi-field property grid. | Remove graphics that merely restate a single resource's power state. Retain useful trends and independently meaningful health, freshness, desired/observed state, attachments and tasks. |
| State shape and vocabulary vary by surface | InstanceStatusBadge.svelte maps Running to a check icon; generic StatusBadge.svelte renders uppercase rounded pills. | Establish typed adapters for power, health and task state. A small green Play means observed Running; it remains a passive status, while Start remains a clearly actionable button. |
| Font and control contracts are not applied consistently | app.css has CHV IBM Plex/system fallback tokens, while Tailwind font aliases remain Roboto-based. The type scale includes 24/28px headings; component utilities mix token and Tailwind defaults. Button.svelte defaults to 40px and applies glow/hover movement. | Reconcile aliases, define the compact scale and variants once, and migrate components intentionally. Do not globally scale down text or tap targets without checking contrast, zoom and coarse-pointer use. |
| Guidance and metadata take permanent space | Many surfaces show explanatory copy continuously; the UI has disclosure/modal/focus pieces but no consistent tooltip/popover usage contract. Native title use is not enough for keyboard, touch or longer help. | Introduce shared tooltip and popover behavior. Keep high-consequence state and action information visible; put short definitions in tooltips, structured help in popovers, and full diagnostics in detail sections. |
| Task controls are detached from the workspace | TaskTray.svelte is a fixed lower-right overlay with its own surface and counts. | Dock task visibility in the shell with reserved layout space and a compact collapsed state; test narrow viewports, Escape/focus return, and content obstruction. |
| Specialized views drift from the product grammar | Architecture Designer has canvas, inspector, findings, run, plan and drift-specific UI. | Apply the shared type/status/action/disclosure vocabulary without flattening the designer workflow or hiding plan consequences and drift evidence. |

The density contract in #1176 is a starting design hypothesis, not a reason to make every view small. Keep compact desktop density for routine inventory work and preserve a comfortable mode, zoom, responsive reflow, readable diagnostics, and larger targets where input modality requires them.

## Scope boundaries and design authorities

### Product scope

- Affected package: SvelteKit frontend in ui/.
- Primary authority: DESIGN.md, ADR-043, ADR-044, ADR-046, ADR-047, ADR-048, and docs/specs/spec/webui-design-system-spec.md.
- Epic findings and decisions: docs/plans/2026-12-21-enterprise-webui-design-campaign.md.
- Expected result: a consistent compact enterprise workspace for inventory, details, overview, operations, provisioning, and Architecture Designer.
- No backend/proto change is planned. If an implementation discovers that a visual requirement needs unavailable API data or altered action authority, stop at that boundary, document the exact contract gap, and create a separately scoped backend issue/PR. Do not infer state or add browser-to-daemon paths.

### Invariants to preserve

1. **Observed state is not desired state.** Running Play is allowed only for a valid observed Running value. Unknown/unobserved, stale, and desired values remain distinguishable.
2. **Power is not health or task progress.** A running instance can be degraded; a completed task must not use the VM-running symbol. Keep domain mappings separate even if they share icon primitives.
3. **A status glyph is passive.** It cannot run Start/Stop. The Start action remains a button with its own name, availability reason, pending feedback and existing confirmation/action policy.
4. **Progressive disclosure does not hide consequences.** Downtime, deletion/retention, exposure, missing observations, exact bulk targets, and material uncertainty remain visible where the decision is made. Help is not a substitute for a confirmation.
5. **Existing data and mutation behavior remains authoritative.** Preserve pagination/filter/sort semantics, full-dataset counts, exact selected resources, stale/refresh behavior, task correlation, error/redaction behavior, links and existing permission/capability policy. All mutations use mutateWithRefresh().
6. **Accessibility remains part of the compact contract.** Preserve focus visibility, keyboard operation, accessible names, target spacing, contrast, high contrast/reduced motion, zoom and reflow. Avoid a separate keyboard stop for each decorative status mark.
7. **Keep components under the repository's Svelte size guard.** Extract cohesive primitives/helpers when needed instead of growing monolithic pages.

## Delivery sequence and gates

Issue dependency relationships are integration prerequisites. Preparatory work (fixtures, screenshots, code ownership notes, test plans) can happen earlier; merging surface migrations before their common contracts are agreed will create rework.

### Phase 0 — implementation readiness

The implementation checkout was created from the reviewed main commit 7306dc64fd6c255dc7336016b374c7eec4292344, rather than the earlier stale checkout. The original design campaign and baseline evidence remain in docs/evidence/webui-ux. After correcting the matrix journey and qualification pipeline, the latest UX16 browser run at a0213ef0 captured all 42 entries without a blocked result, and automated before/after density measurements are recorded in docs/evidence/webui-ux/density.json and density-baseline.json.

**Execution status:** correct base commit, bounded UI scope, automated journey results, and density measurements are recorded. Child issue status refresh and remaining manual/human qualification are tracked separately. No user study result is assumed.

### Phase 1 — design contract and references: #1176 / ED01

Define the type scale, font aliases, spacing/density variants, semantic surfaces, control dimensions/states, normal/exception page layout, and information-placement rules in DESIGN.md, ADR-047/spec as appropriate, and ui/src/app.css. Produce reference layouts for Instances, Instance detail, and Overview in both themes, including healthy, stale, failed, pending and selected-resource conditions.

Use these candidate desktop targets from the issue as testable values: 13px primary/table text; 11–12px secondary text; 18–20px page title; 13–14px section heading; 14–16px toolbar icon; 28–32px compact controls and ordinary inventory rows; table header by 180px at 1440×900; at least 20 complete ordinary rows at that viewport. Review all measurements at 1280×800 too. Do not force exception banners, zoom or touch use into the normal-density measurements.

**Gate:** the documented contract and CSS tokens agree; font resolution is deterministic (including Tailwind aliases); both themes and exception layouts are demonstrated; compact and comfortable/touch rules are explicit. Other issues can prepare tests but should not create their own replacement token scales.

### Phase 2 — state and help primitives: #1177 / ED02 and #1178 / ED03

These can be developed in parallel against the accepted ED01 contract if file ownership is clear. ED02 owns power/health/task adapters and status rendering. ED03 owns tooltip, popover and disclosure usage behavior. Use existing focus, modal and expert-detail pieces; do not create another global overlay manager.

Recommended power mapping: observed Running = small filled green Play; Stopped = neutral square; Paused = amber pause; Failed = red alert; Unknown/Unobserved = neutral question mark; actual transitions = distinct reduced-motion pending indication. Staleness is a separate age/freshness qualifier alongside the last known observation. Shape plus accessible naming must carry meaning when color is unavailable. Use short visible text for critical/rare states where the icon alone is ambiguous.

The tooltip is for short noninteractive definitions and opens on hover/focus; it needs association, a sensible delay, Escape dismissal, viewport collision behavior and usable hover persistence. A popover has a deliberate trigger and may hold longer structured help/links with defined focus behavior. Configuration, logs and full diagnostics stay in deliberate detail surfaces. A disabled action's explanation must be reachable without making the action operable. Touch users need an explicit help/details control where hover is the only current affordance.

**Gate:** typed domain mappings have focused tests; the Running status cannot dispatch a lifecycle action; desired-running/unobserved and Running/degraded remain distinct; help primitives pass mouse, keyboard, touch, zoom and viewport checks; status icons do not create unnecessary tab stops.

### Phase 3 — compact controls: #1179 / ED04

Apply shared compact/comfortable variants to Button.svelte, input/select/text input and the existing filter/action strips. Remove routine decorative glow and positional hover movement, align icon sizes, and make selected, pending, disabled, destructive and focus states consistent. Keep common actions discoverable through compact icon-and-label controls; use icon-only only for familiar actions with accessible names and shared help. Leave infrequent/destructive actions in a clearly grouped menu when the current interaction supports it.

**Gate:** representative VM and host actions, filters, confirmations and disabled states retain their current callbacks/policies and have consistent compact/comfortable variants. The shared controls are stable before shell/page adoption.

### Phase 4 — application shell: #1180 / ED05

Refactor AppShell.svelte, navigation, top command/update status and TaskTray.svelte into one compact workspace. Implement the resizable/collapsible navigation, selected-resource inspector and docked task panel in the accepted layout. Define minimum widths and the narrow-screen fallback before implementation; persist preferences only if an existing store/pattern is appropriate. Reserve panel space instead of obscuring the active work area.

**Gate:** routes still resolve correctly; keyboard and focus flow survives resize/collapse/open/close; task status and tray counts remain live/correct; no main content or important action is occluded at supported viewport sizes; responsive fallback remains operable without a mouse.

### Phase 5 — surface migrations: #1181–#1186 / ED06–ED11

After Phases 1–4 are merged, migrate one bounded surface per issue. The issue dependency graph permits these tasks to proceed in parallel. In practice, parallelize only when contributors do not edit the same shared component/token files; designate one integration owner for shared CSS and resolve visual feedback centrally. Each surface PR consumes shared primitives and avoids introducing a local style system.

| Suggested order | Issue | Implementation slice and specific preservation checks |
|---|---|---|
| 1 | #1181 / ED06 — Inventory | Simplify InventoryListPage.svelte, InventoryTable.svelte, PageHeaderWithAction.svelte, pager and filter toolbar. Replace the metric-card stack/fixed support rail with compact scoped counts and optional inspector. Preserve full-dataset query, sorting, paging, stale warning, exact bulk selection and empty/error states. Verify host and instance inventories, not only one table. |
| 2 | #1182 / ED07 — Resource detail | Align instance identity/status/actions, tabs and properties in VmDetailHeader.svelte, VmDetailSummaryTab.svelte, PropertyGrid.svelte, VMMetricsWidget.svelte and technical details. Remove the single-instance 1/0/1 distribution graphic if it adds no separate operational fact. Keep desired/observed/source/freshness/health/operation, attachments, monitoring and full diagnostic values reachable. |
| 3 | #1184 / ED09 — Tasks, events, diagnostics | Align task list/tray/detail/events and failure causes to the task-specific mapping. Keep operation status, target resource links, timestamps, actual failure details and redaction. Test active, terminal, partial/failed, empty and refresh-error cases. |
| 4 | #1183 / ED08 — Overview | Rework dashboard metric cards and attention/triage panels into a concise first-look view. Keep actionable exceptions, active work and data freshness; reduce decorative or duplicate fleet graphics. Verify that filters/links reach the correct resource or task scope. |
| 5 | #1185 / ED10 — Provisioning and confirmations | Compact wizard, forms and confirmation dialogs using shared controls/disclosures. Keep required fields, validation, supported capabilities, exact consequences and mutation pending/error/result handoff. This is a presentation refinement: retain existing authorization, operation and confirmation semantics. |
| 6 | #1186 / ED11 — Architecture Designer | Migrate designer overview, canvas panels, inspector, plans, apply, run and drift UI to shared typography, status, controls and help. Preserve validation findings, exact plan/diff, apply confirmation, partial results, resource relationships and recovery details. Do not simplify away technical distinctions that make the designer safe. |

Each surface issue exits only when its normal and exceptional states are covered, keyboard/touch use works, the common density contract is met where applicable, and existing workflows/data semantics remain intact. If a page requires an exception to density, document the reason and show it in evidence rather than shrinking its text or hiding information.

### Phase 6 — integrated qualification: #1187 / ED12

Run cross-surface visual, behavioral, responsive and accessibility review on the integrated commit. Coordinate manual accessibility and operator sessions with the remaining acceptance work in #1123 and #1133 from earlier epic #1117; avoid duplicate recruitment/tasks or treating that earlier work as already complete. Prepare fixtures and baseline questions ahead of this phase, but make claims only from real runs.

**Gate:** screenshots and measurements cover Overview, Instances, instance detail, task detail, provisioning, confirmations and Architecture Designer across both themes; desktop/tablet/mobile and 200% zoom; healthy, selected, stale, unknown, pending and failure states. Manual keyboard/screen-reader checks, contrast and target review are linked. Human sessions record task completion, assistance, interpretation errors and accidental actions. The campaign's proposed goal is at least 90% unassisted common-task completion and zero accidental destructive submissions; report the actual sample and outcomes, and leave gaps open if results do not support those targets.

## Current implementation status

The working branch contains implementation changes for every child issue area, but implementation presence does not imply issue completion. The status below tracks this worktree only; acceptance remains governed by each GitHub issue and the integrated #1187 gate.

| Issue | Implementation in this branch | Remaining qualification |
|---|---|---|
| #1176 ED01 | Compact typography, density/control tokens, bundled IBM Plex fonts, semantic light/dark roles | UI checks/build and both-theme captures pass; before/after density recorded (1440×900 table header 352.84→173.38 px, 13→20 complete rows; 1280×800 11→17 rows); manual touch/zoom and operator review remain |
| #1177 ED02 | Typed power, health, and task visual mapping; observed Running has a passive green Play mark | Unit and browser suites pass; manually confirm non-color interpretation with assistive technology |
| #1178 ED03 | Shared tooltip/popover primitives and progressive-help adoption | Automated focus/Escape journeys pass; manually inspect touch invocation, screen-reader announcements, and viewport placement |
| #1179 ED04 | Compact shared controls and filter composition | Unit/browser suites pass; manually review touch targets and zoom use |
| #1180 ED05 | Compact shell, navigation and task tray integration | Browser journeys pass; manually qualify keyboard resize/collapse and focus return |
| #1181 ED06 | Dense inventory presentation, filter disclosure/chips, page-scoped counts and help | 120-record paging, inventory keyboard journeys, and automated density/coarse-target geometry pass; manually review host/task tables and touch use |
| #1182 ED07 | Compact instance/host detail, technical disclosure, state-source vocabulary | Relationship, unknown/stale and diagnostic browser journeys pass; validate human interpretation of technical disclosures |
| #1183 ED08 | Overview metrics and action-focused summary | Both-theme screenshot captures and automated routes pass; operator triage sessions remain |
| #1184 ED09 | Task list/tray/detail status and technical details | Failed-task diagnosis journey passes; operator task-diagnosis session remains |
| #1185 ED10 | Compact provisioning, review and confirmation surfaces | Validation and exact-payload journeys pass; real operator provisioning and consequence comprehension remain |
| #1186 ED11 | Architecture Designer overview/canvas/inspector/plan/run/drift visual migration | Canvas/fleet/drift browser paths pass; operator plan/apply comprehension remains |
| #1187 ED12 | Automated qualification journeys, density measurements, and screenshot evidence | Latest automated run at a0213ef0 has 12/12 journeys, 42/42 verified captures, and 4/4 verified density measurements; manual keyboard/screen-reader and human operator qualification remain pending. Do not claim ED12 complete. |

Issue-level closure, manual qualification, and any follow-up contract/backend issue require their own linked evidence. No child issue has been marked complete by this worktree.

## Issue-by-issue handoff checklist

Use these as the opening notes for implementation PRs. The GitHub task body remains the task-level acceptance authority.

| Issue | Primary owner area | Must produce | Must show before closing |
|---|---|---|---|
| #1176 ED01 | DESIGN.md, ADR-047/spec, ui/src/app.css, page/detail headers | One measured, theme-complete compact design contract and reusable tokens | Typography/font alias agreement, normal + exception reference layouts, 1440×900 and 1280×800 measurement, comfortable/touch/zoom rules |
| #1177 ED02 | InstanceStatusBadge.svelte, StatusBadge.svelte, shared state adapters, tree/table/detail callers | Consistent typed status icon variants for power, health and tasks | Mapping tests, cross-surface consistency, accessibility and proof status is passive |
| #1178 ED03 | shared tooltip/popover/disclosure primitives, existing focus/dialog building blocks | Short-help, structured-help and full-detail usage patterns | Mouse/keyboard/touch/Escape/viewport coverage; no help-triggered mutation; hidden copy remains discoverable |
| #1179 ED04 | Button/Input/Select/TextInput, FilterBar, ActionStrip, lifecycle action components | Shared compact and comfortable controls and toolbar composition | Visual state matrix and preserved callback/disabled/pending/confirmation behavior |
| #1180 ED05 | AppShell, navigation, command/update bar, TaskTray, inspector | Resizable/collapsible compact shell and non-obstructive docked tasks | Resize, focus return, keyboard, responsive fallback, live task and update behavior |
| #1181 ED06 | InventoryListPage, InventoryTable, pager, filters, inventory callers | Full-width dense inventory and optional inspector | Table-start/row targets, hosts + instances, full query/paging/sort/selection/stale/error/empty behavior |
| #1182 ED07 | instance detail header, summary/property/metrics/technical details | Compact identity and technical-depth composition; remove true redundancy | All state dimensions, relationships, attachments, monitoring and diagnostics remain inspectable |
| #1183 ED08 | Overview and attention panels | Action-first overview with restrained metrics/graphics | Correct scopes, actionable links, exceptions, freshness and useful behavior with empty/error data |
| #1184 ED09 | task tray/list/detail/events | Scannable task lifecycle and progressive diagnostic detail | Active/terminal/failed/partial/stale states, resource links, timestamps and redaction |
| #1185 ED10 | VM create wizard/forms and confirmation primitives | Compact forms/confirmation flow using shared controls | Validation, supported capability, action consequences and operation handoff remain clear |
| #1186 ED11 | Architecture Designer canvas/detail/plan/apply/run/drift | Consistent enterprise visual grammar across designer workflow | Findings, plan exactness, apply safety, partial outcomes and drift technical depth remain visible |
| #1187 ED12 | UI fixtures/tests/evidence and manual qualification | Integrated visual/accessibility/operator report | Truthful actual results, linked reproducible evidence, open-gap disposition and coordination with #1123/#1133 |

## Pull request and integration strategy

1. Use the issue number in each implementation branch/PR and keep one PR per bounded issue where practical. Split a child issue further only when it crosses a clear ownership or risk boundary.
2. Merge in dependency order: #1176 → #1177/#1178 → #1179 → #1180 → #1181–#1186 → #1187. Keep the shared token and primitive owner responsible for visual conflict resolution.
3. After ED01, treat token names and status/help APIs as shared contracts. Surface PRs consume them; any needed contract adjustment returns to the owning foundation and is recorded once.
4. PR description must identify changed operator behavior, screens/states, exact tests/checks, screenshot commit/browser/font/fixture, and any deviation from density targets. Include the epic/task links.
5. Do not bundle lifecycle authority, authorization, data-loss, migration, retention or other high-risk behavior changes into a cosmetic PR. If a necessary behavior change is discovered, follow CONTRIBUTING.md high-risk disclosure and supply linked behavioral evidence.

## Validation plan

The checks below were run against this implementation branch. Automated and mocked results do not substitute for manual assistive-technology or operator sessions.

### Targeted checks per change

- **Token/design PR:** cd ui && npm run check; npm run build; screenshot/measurement review in both themes at 1440×900 and 1280×800; 200% zoom and a touch-sized scenario.
- **Status/help/control primitives:** focused Vitest tests for state mappings and component behaviors; Playwright checks for accessible names, passive status, disabled help, keyboard/focus, Escape, hover/focus/touch, viewport collision, reduced motion and zoom.
- **Shell:** focused shell/task/navigation tests; Playwright route, live task/update, keyboard, drawer resize/collapse, mobile reflow and no-obscured-content checks.
- **Inventory:** existing table, pager and selection suites plus representative large fixture (at least the prior UX campaign's 120-record shape); assert table-wide counts/query semantics and exact selection, not only visible rows.
- **Details, Overview, Tasks, Wizard, Designer:** test each data/state branch that compaction can affect; confirm links/actions reach the intended resource/operation and error/empty/stale states retain usable recovery.

### Integrated final checks

Run npm run check, npm test, relevant Playwright suites and npm run build under ui/. Then run the repository-required final quality gates appropriate to the merged change and CI policy. No backend/Rust test suite is needed for presentation-only edits; if a separately justified Rust/proto/API change is introduced, use the component's targeted gates and then the repository-wide gates required by AGENTS.md.

Capture and inspect actual screenshot content for these viewports: 1440×900 and 1280×800 desktop, a tablet width, and 390px mobile. Include both themes and ordinary, selected, pending, stale/unobserved, failed, error and empty states. Record font/browser/fixture and measured header/row/control dimensions. Automated axe checks complement manual keyboard and screen-reader review; neither substitutes for the other. Verify no tooltip/popover/task panel clips or covers a decision-critical control.

### Operator evidence

Coordinate with #1123/#1133 and run actual sessions when participants are available. Suggested cohort and tasks from the campaign: three infrastructure users unfamiliar with CHV and two experienced operators; locate an instance, interpret Running versus Start, understand Running with degraded health, identify unknown/stale observation, use help, diagnose a failed task, provision, and understand destructive/downtime consequences. Record correct interpretation, completion, time, assistance, errors and accidental submissions. Do not claim the proposed 90%/zero-accidental-action goal from mock data or team review alone.

### Executed validation results

| Check | Result |
|---|---|
| npm run check | Passed. Svelte size guard passed (311 components, 23 ratcheting legacy entries); Svelte diagnostics reported 0 errors and 0 warnings. |
| npm test | Passed: 165 test files and 1,438 tests. |
| npm run build | Passed with the static adapter. The build emitted a non-blocking INEFFECTIVE_DYNAMIC_IMPORT warning for mixed static/dynamic imports of src/lib/api/client.ts. |
| Full Playwright suite | Passed: 269 passed, 3 skipped, 0 failed out of 272 Chromium cases against the local mock BFF at http://127.0.0.1:8888. The three skipped cases are the real-Rust-BFF journeys gated on REAL_BFF_BASE_URL and REAL_BFF_E2E_PASSWORD; run them through the dedicated real-BFF CI job. |
| UX16 automated qualification | Passed on clean a0213ef0: 12/12 journeys, 22/23 consequence items passed (1 pending manual), 42/42 verified PNG captures across both themes and 1440/1280/1024/390 widths plus 640×400 CSS px @ 2× DPR zoom captures. Density runner verified 4/4 measurements. See docs/evidence/webui-ux/results.json, journeys/, screenshots/, density.json, and density-baseline.json. |
| Compact density measurement | Verified at 1440×900 and 1280×800 in light/dark: table header 173.38 px (baseline 352.84), 20 complete rows at 1440×900 and 17 at 1280×800 (baseline 13/11), row height 32 px (baseline 37.06), page title 20 px (baseline 28), create/search/filter controls 32 px (baseline 40/37.5/absent), detail heading 20 px (baseline 24), Technical details 32 px, body 14 px; bundled IBM Plex fonts verified loaded/rendered. Baseline 7306dc64 wrote measurements before failing branch-specific font/selector assertions; see evidence.md for provenance caveats. |
| Human qualification | Pending. No manual screen-reader session or operator usability study was run. Do not report task completion, time-on-task, or the proposed 90%/zero-accidental-action target. |

### Next-agent handoff

Continue from branch codex/1175-enterprise-webui, based on 7306dc64fd6c255dc7336016b374c7eec4292344. Inspect the branch head and worktree before editing, preserve the implemented UI and evidence, and do not repeat broad repository discovery. Read this plan, DESIGN.md, and the campaign evidence, then refresh GitHub state for #1175 and #1176–#1187 before making issue-status claims.

The next phase is human qualification on top of the recorded automated evidence: review the before/after density measurements at 1440×900 and 1280×800, manually test keyboard and screen-reader operation, and arrange real operator sessions coordinated with #1123/#1133. Record participants/roles, build SHA, task outcomes, assistance, errors, state interpretation, and accidental actions. Run the three real-BFF journeys in their dedicated CI job when available, and re-run UI checks after any follow-up changes. The mock BFF journeys, density measurements, and screenshot matrix prove automated rendering and interaction only; they do not prove behavior against the real control plane or intuitive use with operators. Keep the state-source, lifecycle, authorization, mutation, redaction and confirmation invariants above. Do not change issue state for #1187 or #1175 from automated output alone.

**Update 2026-12-22:** this branch was merged as PR #1188 (82618dd1). The real-BFF CI job already passed on the PR head (3 passed). The remaining human qualification is planned in [2026-12-22-epic-1175-ed12-human-qualification-plan.md](2026-12-22-epic-1175-ed12-human-qualification-plan.md). Work from main, not from codex/1175-enterprise-webui.

## Completion criteria

The epic is complete when:

- all twelve child issues meet their acceptance criteria and are linked to implementation evidence;
- all migrated surfaces use the same approved tokens and semantic primitive contracts;
- compactness is demonstrated through actual dimensions and useful information density, not font reduction alone;
- Running Play consistently means observed Running and remains distinct from health, task state and Start action;
- technical information and decision-critical consequences remain available at the appropriate interaction point;
- existing query, task, navigation, action, confirmation, permission, redaction and mutation semantics remain correct;
- both themes, responsive states, zoom and keyboard/screen-reader paths have evidence;
- actual human feedback and any outstanding limitation are recorded truthfully, coordinated with #1123/#1133;
- open deviations have an owner and disposition instead of being hidden by closing the epic.
