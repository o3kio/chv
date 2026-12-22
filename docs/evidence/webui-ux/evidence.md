# P4-UX16 / #1133 WebUI Operator Qualification Evidence

> **Curated screenshot gallery:** [`gallery.md`](gallery.md) presents selected
> actual captures from this run with the same mocked-fixture and non-claim
> caveats.

> **Scope caveat:** these are mocked browser tests and deterministic route assertions. They are **not production proof** and do not exercise a live control plane, agent, or Cloud Hypervisor host. Automated route-click counts and wall-clock test durations are also **not** human usability, comprehension, or time-on-task measurements. Role journeys exercise client-side `chv_role` cookie UI gating only against identical mocked responses; server-side authorization is not tested.

## Status

| Item | Result |
|---|---|
| Implementation / tested commit | `a0213ef05eeb1569b35625ad463e239b7fc00b2e` — `fix(ui): finish epic 1175 review and qualification pipeline` (clean worktree on `codex/1175-enterprise-webui`; base `7306dc64fd6c255dc7336016b374c7eec4292344`) |
| Automated qualification | **12/12 journeys passed**; Playwright 58.68 s, full runner 82.99 s |
| Consequence checklist | 22 passed, 0 observed-unresolved, 0 blocked, 1 pending (23 total) |
| Screenshot inventory | **42/42 expected actual PNG files verified on disk by signature + IHDR dimensions**, 0 blockers, 0 missing, 0 invalid, 0 dimension mismatches, 0 unreported files |
| Compact density measurement | **Verified (4/4)** at 1440×900 and 1280×800 in light and dark themes. At 1440×900 the Instances table header starts at **173.38 px** (target ≤180 px) with **20 complete unexpanded rows** (target ≥20); at 1280×800 it shows 17 complete rows. Row height 32 px, table text 13 px, page title 20 px, create/search/filter 32 px; detail heading 20 px, Technical details summary 32 px; bundled IBM Plex fonts loaded and rendered |
| Density baseline `7306dc64` | Isolated baseline measurement wrote **352.84 px** table header and **13 / 11** complete rows at 1440×900 / 1280×800, 37.06 px rows, 28 px page title, 40 px create button, 37.5 px search input, 24 px detail heading, and unbundled IBM Plex font fallback (`usesBundledFamily: false`). See [Density measurement](#density-measurement) for provenance and caveats |
| Baseline `14606b13ee6d` | Attempted in an isolated checkout with the updated qualification harness: **0 passed / 12 failed**; only 6/42 captures verified, 36 explicit blockers; screenshot-matrix failed and its checklist item is blocked |
| Unresolved product findings | **None in this run** — technical-details recorded-failure redaction uses the shared sanitizer; see [Verification notes and limitations](#verification-notes-and-limitations) |
| Human usability study | **WAIVED by maintainer ruling (2026-12-22)** — 0 recorded sessions; user response: "confirm everything is as expected, no need for other participants, demo user group confirmed that"; see [manual/operator-sessions.md](manual/operator-sessions.md) and the maintainer qualification ruling below |
| Manual keyboard / screen-reader verification | **WAIVED by maintainer ruling (2026-12-22)** — no real AT session; user marked checklist rows "User Approved" without AT/version or OS/browser details; see [manual/keyboard-screen-reader.md](manual/keyboard-screen-reader.md) and the maintainer qualification ruling below |
| Color contrast qualification | **Not claimed** — Axe `color-contrast` disabled (owned by UX02 / #1119) |

> **Maintainer qualification ruling (2026-12-22).** The maintainer reviewed the
> automated qualification evidence, the recorded blanket user confirmation
> ("confirm everything is as expected, no need for other participants, demo
> user group confirmed that"), and the project qualification policy that the
> current-host nested-virtualization test substrate is the authoritative truth
> (with hardware behavior assumed equivalent when the nested run has no
> problems). The maintainer ruled that the available evidence is accepted as
> sufficient to close ED12/#1187, UX15/#1123, UX16/#1133, and the tracking
> epics #1175/#1117. The missing real-AT session and per-session human study
> records are waived by this explicit maintainer decision, not recorded as
> executed evidence; the factual limitations below remain true and the
> product caveats (mocked fixture, no client-side authorization claim, Axe is
> not WCAG conformance, color contrast not claimed) still apply.

## Tested commit and reproduction

The refreshed run started from a clean worktree at `a0213ef05eeb1569b35625ad463e239b7fc00b2e` (`worktreeCleanAtStart: true`, no dirty entries). The gitignored local dependency directory `ui/node_modules` is not committed.

```bash
export PATH=/tmp/opencode/node22/bin:$PATH
node ui/scripts/ux16-qualification.mjs --port=4650 --out=docs/evidence/webui-ux
```

The runner reads the existing `baseline-attempt.json` in the output directory, snapshots repository cleanliness before touching output directories, builds the UI, starts an isolated preview server on port 4650 (failing if the port is occupied), runs `tests/e2e/ux16-operator-qualification.spec.ts` and then `tests/e2e/ux16-density.spec.ts` separately (`--workers=1`) against that same preview, verifies every reported PNG and the generated `density.json` on disk, and writes `results.json`, `journeys/*.json`, `screenshots/*.png`, and `density.json`. Missing, blocked, invalid, or dimension-mismatched required screenshots, unreported PNG files, or missing/invalid density output fail the run and make the runner exit nonzero.

Recorded commands (Node `v22.24.0`, Playwright `1.66.0` / Chrome for Testing `160.0.8195.19`, Linux x64):

| Step | Command | Result | Duration |
|---|---|---|---|
| Build | `npm --prefix ui run build` | exit 0 | 13,953 ms |
| Preview | `npm --prefix ui run preview -- --port 4650 --host localhost` | ready HTTP 200 | 824 ms |
| Qualification journeys | `ui/node_modules/.bin/playwright test tests/e2e/ux16-operator-qualification.spec.ts --reporter=json --workers=1` | exit 0, 12/12 passed | 59,113 ms |
| Density measurement | `ui/node_modules/.bin/playwright test tests/e2e/ux16-density.spec.ts --reporter=json --workers=1` | exit 0, 2/2 passed | 9,032 ms |

Additional validation performed on the tested tree (real non-symlinked `ui/node_modules`):

- `npm --prefix ui run check` — exit 0, 0 errors / 0 warnings; Svelte size guard passed (311 components, 23 ratcheting legacy entries).
- `npm --prefix ui test` — 165 test files / 1,438 tests passed.
- `npm --prefix ui run build` — exit 0 (run by the qualification harness), with the non-blocking `INEFFECTIVE_DYNAMIC_IMPORT` warning for `src/lib/api/client.ts`.
- Full Playwright suite — 269 passed, 3 skipped, 0 failed (5.2 min). The three skipped cases are the real-Rust-BFF journeys gated on `REAL_BFF_BASE_URL` / `REAL_BFF_E2E_PASSWORD`. They ran in the dedicated CI job "Real-BFF E2E" on PR head `b69e9bba` (run 50889958507, job 157083341911): 3 passed (19.6 s), and passed again on main `16edcdb4` (run 50967840637). Scope: login, overview contract, invalid-credential fail-closed. This does not exercise the UX16 fixture surfaces, lifecycle mutations or server-side role authorization.
- `make docs-check` — exit 0; `git diff --check` — exit 0.

Artifacts:

- `docs/evidence/webui-ux/gallery.md` — curated gallery of selected actual captures with scope, fixture, reproduction, and non-claim caveats.
- `docs/evidence/webui-ux/results.json` — machine-derived run record, journey results, commands, checklist, screenshot/density verification, baseline record, human-study pending status.
- `docs/evidence/webui-ux/journeys/*.json` — one metric file per journey (checks, assertions, consequence checklist, browser instrumentation, observed mutations); canonical metric output directory.
- `docs/evidence/webui-ux/screenshots/` — 42 actual PNG captures.
- `docs/evidence/webui-ux/density.json` — current-branch compact density measurement for the 120-instance fixture.
- `docs/evidence/webui-ux/density-baseline.json` — isolated `7306dc64` density baseline measurement.
- `docs/evidence/webui-ux/baseline-attempt.json` and `baseline-results.json` — measured `14606b13` baseline qualification attempt with the updated harness and its raw runner results.
- `ui/scripts/ux16-qualification.mjs` and `ui/scripts/ux16-qualification-lib.mjs` — reproducible runner and PNG/blocking-failure/density verification helpers.
- `ui/tests/e2e/ux16-qualification-fixtures.ts`, `ui/tests/e2e/ux16-operator-qualification.spec.ts`, and `ui/tests/e2e/ux16-density.spec.ts` — deterministic fixture, mocks, journeys, and density assertions.

## Fixture and dataset

All tests run against a deterministic Playwright-routed BFF/API fixture with fixed clock `2026-12-20T12:00:00.000Z` and no live backend mutation:

- **120 instances** (`vm-001`…`vm-120`) across 3 paginated pages, with mixed observed/desired/failed/unobserved states and capabilities; truthful per-page summaries.
- **Target instance `vm-047` `checkout-api-047`** on `node-2`: 2 volumes (`checkout-root` 80 GiB `vda`, `checkout-data` 200 GiB `vdb`), 2 NICs (`default-net` net-1 DHCP `10.20.0.47`, `tenant-backend` net-2 Static `10.30.0.47`), 2 snapshots, and failed task `task-failed-047` with sensitive-looking diagnostic markers.
- **Unobserved/stale instance `vm-063` `ledger-worker-063`** on `node-3` (`desired=Running`, `observed=null`, source `desired`).
- **4 hosts**: `node-1`/`hv-01` and `node-2`/`hv-02` healthy/schedulable, `node-3`/`hv-stale` stale, `node-4`/`hv-unknown` unknown with null ages preserved.
- Delayed and failed mutation gates for bounded concurrency/partial failure, drift report fixture, and deterministic tasks/events. Role selection is **client-side only**: the fixture sets the `chv_role` cookie consumed by UI gating, while all mocked BFF/API responses are identical across roles and do not enforce server-side authorization.
- Waits use hydration/visible-outcome assertions; no fixed sleeps or `waitForTimeout` in the qualification spec/fixtures.

## Automated journey results

| Journey | Persona / role | Status | Metric ms | Playwright ms | Clicks | Key activations | History navigations |
|---|---|---|---:|---:|---:|---:|---:|
| `search-single-entry` | novice-infrastructure / admin | passed | 657 | 740 | 1 | 3 | 2 |
| `inventory-pagination-120` | novice-infrastructure / admin | passed | 667 | 717 | 3 | 0 | 4 |
| `stale-unknown-offline` | novice-infrastructure / admin | passed | 1,446 | 1,496 | 4 | 0 | 5 |
| `failed-task-diagnosis` | expert-operator / admin | passed | 765 | 812 | 4 | 4 | 4 |
| `technical-details-migrate-delete` | expert-operator / operator | passed | 11,424 | 11,469 | 14 | 2 | 1 |
| `guided-create-from-image` | novice-infrastructure / operator | passed | 814 | 860 | 5 | 1 | 1 |
| `bulk-bounded-concurrency` | expert-operator / operator | passed | 926 | 970 | 9 | 1 | 1 |
| `bulk-partial-failure-shutdown` | expert-operator / admin | passed | 11,350 | 11,400 | 12 | 0 | 1 |
| `architecture-drift` | expert-operator / operator | passed | 696 | 758 | 5 | 0 | 1 |
| `viewer-authorization` | cross-role / viewer | passed | 776 | 834 | 2 | 2 | 2 |
| `keyboard-axe-reflow` | cross-role / admin | passed | 14,110 | 14,166 | 4 | 4 | 16 |
| `screenshot-matrix` | cross-role / admin | passed | 13,634 | 13,704 | 20 | 0 | 42 |

> Click, key-activation, and history-navigation counts are machine instrumentation from automated route-click journeys (`sessionStorage['__ux16_metrics']`). They are **not** human usability, effort, or task-time measurements and must not be cited as such.

### Functional and safety assertions

- **Single search entry:** one visible search trigger opens one Command palette; `Ctrl+K`, `Escape` focus restoration, and `Enter` routing to a loaded instance are verified. Coverage text states 4 hosts / 100 loaded instances (bounded loaded set of the 120-record fixture) and that unloaded records are not indexed.
- **Pagination and truthful summaries:** 120 records render across 3 pages of 50; page 1 reports 36 observed vs 40 desired running and 4 without observation; failed filter returns 10 rows with truthful page summary.
- **Unknown/stale/offline explainability:** stale host and detail are labeled stale observation; unobserved host says `Not observed` (never `Offline`); unobserved instance row shows `Running (desired)` + `pending-observation`; detail explains desired projection vs missing agent observation. A failed refresh retains last-known metrics and a stale notice, then clears it on successful refresh.
- **Failed operation in one activation:** expanded tray exposes the failure cause; one keyboard activation on the tray task link opens canonical task detail, and one activation on the resource timeline link opens the same task detail. Sanitized tray/task-detail/timeline/related-events assertions confirm fixture password/token/session/PATH markers are absent there.
- **Technical details disclosure:** attachments and placement are inspected through the single Technical details disclosure (one disclosure element, 2 volume links, 2 network links, host `node-2` link). Recorded failure diagnostics use the shared `sanitizeDiagnosticText` helper from `ui/src/lib/webui/task-detail.ts` in `VmTechnicalDetails`, `VolumeTechnicalDetails`, and `HostTechnicalDetails`: fixture password/bearer/session/PATH markers are absent while complete non-sensitive placement failure prose remains rendered as selectable text. Component tests cover secret/session/PATH/raw-env redaction, normal failure preservation, and text-only rendering; `technicalDetailsRedaction` passed.
- **Migration:** `VmMigrateModal` shows the full-transfer downtime warning, requires disabled-by-default `pause_first`, excludes current/non-schedulable hosts, and sends `{vm_id:'vm-047', action:'migrate', target_node_id:'node-1', pause_first:true, force:false}` only after cancel/Escape checks issue zero mutations.
- **Delete typed-confirmation cancel safety:** delete requires the exact instance name; mismatched confirmation keeps submit disabled; Cancel and Escape issue zero delete requests.
- **Guided provisioning:** 3-step create requires a deliberate ready-image choice, explains prerequisites, preserves inputs after discard-cancel, reviews exact configuration, and sends the explicit image/network/placement payload. Closing a dirty wizard requires confirmation and Keep editing preserves values. Delayed submit gates then reports terminal success with reference. Cloud-init SSH key/userdata are absent from browser storage, cookies, URL, console, and post-submit state.
- **Bounded bulk actions:** bulk start opens an explicit review dialog with initial focus on Cancel; Escape sends 0 requests; concurrency stops at 3 with 2 queued; stopping queued submissions converts them to not-submitted without sending, while in-flight accepted work completes. Partial failure reports 2 accepted / 1 rejected truthfully with canonical investigate link; retry resends only the rejected instance; graceful shutdown sends `force:false` for both eligible running instances.
- **Architecture drift:** panel labels `Desired (applied)` vs `Observed (runtime)`, shows both findings with before/after values, states reconciliation is manual and never auto-applied, and refresh sends only `force_refresh:true` with zero mutation requests.

### Consequence-explanation checklist

Derived from actual assertions and observed run output (full entries in `results.json`):

| Journey | Item | Status | Evidence |
|---|---|---|---|
| search-single-entry | singleSearchEntry | passed | One visible trigger opened exactly one Command palette; Ctrl+K, Escape focus restore, Enter routing verified. |
| search-single-entry | searchLoadedInventoryCoverage | passed | Coverage stated 4 hosts / 100 loaded instances and excluded unindexed records. |
| inventory-pagination-120 | paginationAndTruthfulSummary | passed | 120 records / 3 pages of 50; truthful 36 observed, 40 desired, 4 unobserved; failed filter 10 rows. |
| stale-unknown-offline | unknownAndStaleExplained | passed | Stale warning tones; `Not observed` not `Offline`; `Running (desired)` + `pending-observation`; detail explains desired vs missing observation. |
| stale-unknown-offline | offlineRetainsLastKnown | passed | Failed refresh keeps metrics plus stale notice; success clears notice. |
| failed-task-diagnosis | failedOperationOneActivation | passed | Tray cause plus one-activation tray and resource-timeline routes to same task detail. |
| failed-task-diagnosis | failureDiagnosisRedaction | passed | Sanitized tray/task-detail/timeline/events omit fixture secret markers. |
| technical-details-migrate-delete | technicalDetailsRedaction | passed | `VmTechnicalDetails` recorded failures sanitized password/bearer/session/PATH markers via shared helper while preserving complete non-sensitive prose as text. |
| technical-details-migrate-delete | technicalDetailsOneDisclosure | passed | One disclosure exposed 2 volumes, 2 networks, host `node-2`. |
| technical-details-migrate-delete | migrateDowntimeWarning | passed | Downtime warning, required pause-first, valid targets, cancel/Escape zero mutation, exact payload. |
| technical-details-migrate-delete | deleteTypedConfirmationSafety | passed | Exact-name requirement; mismatch disabled; cancel/Escape zero delete requests. |
| guided-create-from-image | guidedCreateFromImage | passed | Deliberate image choice, prerequisites, cancel preserve, review, explicit payload. |
| guided-create-from-image | createCancelSafety | passed | Dirty-close confirmation/Keep editing; delayed submit gated; terminal success reference. |
| guided-create-from-image | createSecretsNotPersisted | passed | SSH key/userdata absent from storage, cookies, URL, console, post-submit state. |
| bulk-bounded-concurrency | bulkBoundedNoAccidentalSubmit | passed | Review dialog Cancel focus, Escape 0 requests, stop-at-3/2 queued, stop queued unsent, in-flight completes. |
| bulk-partial-failure-shutdown | bulkUnsavedRetryAndGracefulShutdown | passed | Truthful 2/1 result, canonical link, retry rejected only, `force:false` shutdown. |
| architecture-drift | driftDesiredObservedNonAutoApply | passed | Desired vs observed values, manual/non-auto-apply text, refresh `force_refresh:true` only. |
| viewer-authorization | roleAuthorization | passed | Client-side role gating only: viewer `chv_role` cookie disabled bulk with role reason and detail lifecycle/Migrate/Delete; keyboard activation opens no dialog and issues zero writes. Responses identical across roles; no server-side authz claim. |
| keyboard-axe-reflow | keyboardAndFocus | passed | Tray Enter/Escape, palette Ctrl+K/Escape, bulk dialog Cancel focus/Escape verified via keyboard. |
| keyboard-axe-reflow | accessibilityAxe | passed | 7 Axe runs, 0 violations (`color-contrast` excluded, not claimed). |
| keyboard-axe-reflow | reflowAndZoomEquivalence | passed | No page overflow at 390px, 640×800 width/reflow, and CDP 640×400 CSS px @ 2x DPR (1280×800 at 200% browser zoom). |
| keyboard-axe-reflow | manualKeyboardScreenReader | **waived** | Real-AT pass NOT RUN; user marked rows "User Approved"; waived by 2026-12-22 maintainer ruling; see [manual/keyboard-screen-reader.md](manual/keyboard-screen-reader.md). |
| screenshot-matrix | screenshotsBothThemesWidths | passed | 42 actual PNGs across themes/widths/zoom verified by signature/IHDR dimensions; 0 blockers. |

## Client-side role gating results (not server-side authorization)

The `viewer-authorization` journey passed against the client-side role cookie: with `chv_role=viewer`, bulk actions are disabled with the shared role explanation; instance detail lifecycle, Migrate, and Delete controls are disabled/`aria-disabled`; keyboard activation opens no dialog and produces zero mutation/network write requests. The fixture sets only the `chv_role` cookie consumed by the UI; mocked BFF/API responses are identical for admin, operator, and viewer. Admin and operator journeys exercise the enabled UI paths separately, but **server-side authorization enforcement is not verified** by this evidence.

## Keyboard, Axe, and reflow results

- **Keyboard/focus:** tray Enter/Escape focus restoration, palette Ctrl+K/Escape focus restoration, and bulk dialog initial Cancel focus plus Escape were verified through keyboard `press` events. Automated only.
- **Axe:** tags `wcag2a`, `wcag2aa`, `wcag21a`, `wcag21aa`, `wcag22aa`; `target-size` enabled; `color-contrast` disabled (UX02 / #1119).

| Axe surface | Passes | Incomplete | Violations |
|---|---:|---:|---:|
| dashboard 1440 light | 31 | 0 | 0 |
| instances 1440 light | 29 | 0 | 0 |
| instance detail with technical disclosure open 1440 light | 29 | 0 | 0 |
| task detail 1440 light | 30 | 1 | 0 |
| bulk confirmation dialog 1440 light | 23 | 0 | 0 |
| dashboard 640px width/reflow | 29 | 0 | 0 |
| instance detail 640×400 CSS px @ 2x DPR (200% zoom) | 27 | 0 | 0 |

  `incomplete` items require manual review and are not counted as passes. **Color contrast is not qualified by this evidence.**

- **Reflow/zoom:** 11 checks all recorded `documentScrollWidth === documentClientWidth === bodyScrollWidth === innerWidth` (no page-level horizontal overflow): 390×844 and 640×800 across `/`, `/vms`, `/vms/vm-047`, `/tasks/task-failed-047` (8 checks), plus 3 checks at `640×400` CSS px at 2× DPR via CDP `Emulation.setDeviceMetricsOverride` with `screenWidth=1280`, `screenHeight=800`, `deviceScaleFactor=2` for `/`, `/vms`, and `/vms/vm-047` only. The asserted zoom geometry is `innerWidth=640`, `innerHeight=400`, `devicePixelRatio=2`, labelled as emulation of a 1280×800 viewport at 200% browser zoom. The plain `640×800` checks are width/reflow checks, not 200% zoom emulation.
- **Manual keyboard/screen-reader verification was not run with a real AT**; the user marked checklist rows "User Approved" without AT/version or OS/browser details. This is waived by the 2026-12-22 maintainer qualification ruling above (not recorded as an AT pass). See [manual/keyboard-screen-reader.md](manual/keyboard-screen-reader.md).

## Screenshot inventory and PNG verification

All files live under `docs/evidence/webui-ux/screenshots/`. The runner decodes the 8-byte PNG signature and the IHDR width/height from each file on disk, compares those dimensions against the expected viewport dimensions and the recorded `pixelWidth`/`pixelHeight` metadata, and counts only fully verified captures. The screenshot-matrix journey records 0 blockers; the qualification runner fails if any required screenshot is missing, blocked, invalid, dimension-mismatched, or if an unreported PNG is present in the output directory. Verification helper tests live in `ui/src/lib/webui/ux16-qualification-lib.test.ts`.

Recorded verification: **42 actual PNG files, 42 verified captured, 0 blocked, 0 missing, 0 invalid, 0 dimension mismatches, 0 unreported files**.

| Group | Files | Count | Dimensions |
|---|---|---:|---|
| Primary surfaces × themes × widths | `ux16-{light,dark}-{1440,1280,1024,390}-{dashboard,instances,instance-detail,task-detail}.png` | 32 | 1440×900, 1280×800, 1024×768, 390×844 |
| Migrate dialog and drift panel | `ux16-{light,dark}-{1440,390}-{migrate-dialog,drift-panel}.png` | 8 | 1440×900, 390×844 |
| 200% zoom-equivalent captures | `ux16-light-640-2x-{dashboard,instance-detail}.png` | 2 | PNG 640×400; asserted viewport `innerWidth=640`, `innerHeight=400`, `devicePixelRatio=2` via CDP metrics `640×400@2x`, screen `1280×800` |

Captures use animations disabled. Light and dark theme captures were verified distinct during generation; no screenshot blocker was required for the post-change matrix.

## Density measurement

`ui/tests/e2e/ux16-density.spec.ts` measures rendered browser geometry for the deterministic 120-instance fixture at `1440×900` and `1280×800` in both light and dark themes. Light and dark measurements are identical within each viewport. The qualification runner writes the branch result to `docs/evidence/webui-ux/density.json` and verifies that it contains all 4 expected measurements.

| Measurement | Baseline `7306dc64` | Branch `a0213ef0` | Target / note |
|---|---:|---:|---|
| Instances table header top (1440×900) | 352.84 px | **173.38 px** | ≤180 px met |
| Complete unexpanded rows (1440×900) | 13 | **20** | ≥20 met |
| Complete unexpanded rows (1280×800) | 11 | **17** | Reviewed at 1280×800 |
| Table row height | 37.06 px | 32 px | Compact target |
| Table cell / header font size | 13 / 11 px | 13 / 11 px | Primary text 13 px retained |
| Instances page title | 28 px | **20 px** | 18–20 px compact title |
| Create / search / filter toggle heights | 40 / 37.5 / absent px | **32 / 32 / 32 px** | Compact controls |
| Instance detail heading | 24 px | **20 px** | Compact heading |
| Detail action button heights | 30.39 px | 30.39 px | Preserved |
| Technical details summary height | 32 px | 32 px | Preserved |
| Instance detail body text | 14 px | 14 px | Preserved |
| Bundled IBM Plex fonts loaded/rendered | false | **true** | Sans + mono verified via font loading and fallback-width probe |

The branch `density.json` was generated by the qualification run at `2026-12-21T20:08:31.938Z` (Chromium `160.0.8195.19`). The branch density test also passed its automated coarse-pointer scenario at 1280×800, asserting 40 px minimum targets and no viewport overflow while preserving table data/ARIA semantics; this is automated geometry, not manual touch review.

**Baseline density provenance:** `docs/evidence/webui-ux/density-baseline.json` was generated at `2026-12-21T17:57:59.821Z` in an isolated detached worktree at `7306dc64fd6c255dc7336016b374c7eec4292344` with baseline application source unmodified and the branch `ux16-density.spec.ts` measurement test copied in. That baseline run wrote the JSON measurement before failing branch-specific assertions (the baseline lacks bundled IBM Plex faces and the new filter/control selectors), and the baseline coarse-pointer test failed on the missing new selector. The baseline JSON therefore records usable baseline geometry/font evidence, not a passing baseline suite. These are automated browser measurements only; comfortable/touch manual review, 200% zoom review, and operator assessment remain manual qualification work.

## Baseline attempt (`14606b13ee6d`)

Baseline commit `14606b13ee6d929d64630612c2a175d8642f3665` (`docs(release): record rc.23 passing exact-tag lanes (#1113)`) was checked out in a temporary isolated git worktree at `/tmp/opencode/ux16-baseline` (removed after the attempt; release refs/tags and host state were not modified). The updated spec/fixtures/runner (including shared PNG verification and blocking screenshot-matrix failure semantics) were copied in without modifying baseline application source. Because the baseline `ui/playwright.config.ts` hardcodes port 4173, a temporary harness config pointed Playwright at the runner preview on port 4651 and reduced `expect`/action/navigation/test timeouts (`expect` 500 ms, action 2000 ms, navigation 5000 ms, test 20 s, screenshot-matrix 60 s) to bound the attempt. The baseline UI build succeeded; the recorded attempt ran with `--skip-build`.

Recorded command:

```bash
node ui/scripts/ux16-qualification.mjs \
  --out=/tmp/opencode/ux16-baseline-out --port=4651 --skip-build \
  --config=/tmp/opencode/ux16-baseline/ui/playwright.ux16.baseline.config.ts
```

Measured outcome (`baseline-attempt.json`, raw in `baseline-results.json`):

- Preview ready in 806 ms; Playwright ran 64.77 s with exit code 1; full runner 66.27 s.
- **0/12 passed**, **12/12 failed**. Eleven journeys failed before completion (missing command palette dialog, pager label, freshness labels, task tray panel, technical-details disclosure, guided create controls, bulk action bar, drift desired/observed text, etc.).
- `screenshot-matrix` produced only **6/42** required captures (4 drift-panel captures plus 2 zoom dashboard/instance-detail captures) and recorded **36 explicit blockers** for missing baseline selectors/features. The updated screenshot-matrix test failed and marked its consequence checklist item **blocked** rather than passed. The 6 actual baseline captures passed PNG signature/IHDR dimension verification; they are not part of the post-change inventory. Blockers are enumerated in `baseline-results.json`/`baseline-attempt.json`.
- Because the 11 non-screenshot journeys failed before completion and `screenshot-matrix` failed on 36 blockers, baseline completion counts, click/navigation metrics, and consequence checklist entries are **unavailable/blocked for those journeys** and are not inferred.
- Baseline timings were measured under reduced harness timeouts and failure short-circuiting; they are **not** directly comparable to post-change wall-clock durations and are not human task times.

## Verification notes and limitations

1. **Technical-details failure redaction:** VM, volume, and host technical-details surfaces sanitize recorded failure diagnostics with the shared `sanitizeDiagnosticText` helper from `ui/src/lib/webui/task-detail.ts` (rendered as text only). Component tests assert password/bearer/session/PATH/raw-env redaction and preservation of complete non-sensitive prose. The UX16 journey asserts the markers are absent and normal failure prose is present; `technicalDetailsRedaction` is **passed**, and there are no `observed-unresolved` checklist entries or unresolved product findings in this run.
2. **Color contrast not qualified:** Axe `color-contrast` is disabled in UX16 and owned by UX02 / #1119; no contrast claim is made.
3. **Axe incomplete item:** 1 incomplete item on task detail 1440 requires manual review; the rule ID is NOT RECORDED and the user marked the manual verdict "User Approved" without AT/DevTools detail; it is not counted as a pass. See [manual/keyboard-screen-reader.md](manual/keyboard-screen-reader.md).
4. **Manual keyboard and screen-reader verification was not run with a real AT:** no AT name/version, OS/browser, build SHA, or Axe rule ID was recorded; the user marked checklist rows "User Approved". This evidence gap is waived by the 2026-12-22 maintainer qualification ruling. See [manual/keyboard-screen-reader.md](manual/keyboard-screen-reader.md).
5. **Human usability study was not run:** 0 recorded sessions, no participant IDs, per-task scores, timings, or write logs were supplied; the user confirmed consent and responded "confirm everything is as expected, no need for other participants, demo user group confirmed that". This evidence gap is waived by the 2026-12-22 maintainer qualification ruling. See [manual/operator-sessions.md](manual/operator-sessions.md) and below.
6. **Mocked environment and client-role limitation:** all automated journey assertions run against Playwright route mocks in a preview build. They are not production proof and do not validate real backend, server-side authorization enforcement, or Cloud Hypervisor behavior. Role journeys only verify client-side UI gating from the `chv_role` cookie while responses stay identical.
7. **Baseline limitations:** the `14606b13` qualification attempt is an attempted run with many blocked journeys/captures under a bounded harness, not a full baseline measurement. The `7306dc64` density baseline wrote measurements before failing branch-specific assertions, and its coarse-pointer scenario failed on the new selector; use its geometry/font values with that provenance.
8. **Density scope:** density measurements cover the deterministic 120-instance fixture at 1440×900 and 1280×800 only and do not cover exception banners, manual touch/comfortable-mode review, or operator usability.

## Human usability study protocol and targets

**Status: WAIVED by maintainer ruling (2026-12-22); sessions NOT RUN.** Participants required: at least **3 infrastructure users unfamiliar with CHV** and **2 experienced operators where available**. Recruited: **0**; completed: **0**. No per-session human timings, completion rates, or recorded operator-session feedback exist; the non-quantitative user statements in [`manual/`](manual/) are not session results, and no quantitative result is claimed.

Targets:

- **Unassisted completion:** ≥90% of common tasks completed unassisted.
- **Accidental destructive submissions:** 0 (including delete/migrate/forced shutdown without deliberate confirmation).
- **State explanation:** correct desired vs observed vs stale/unknown explanation.
- **Find instance:** through one search entry.
- **Task context:** reachable in one activation from the task tray or resource timeline/detail.
- **Technical details:** attachments/placement reached in one disclosure.

Protocol:

1. Recruit ≥3 participants unfamiliar with CHV/infrastructure operations and 2 experienced operators where available; record roles and prior experience without fabricated data.
2. Run moderated sessions on a clean seeded build using the documented fixture or lab environment; give no coaching unless blocked, and record assistance separately.
3. Tasks: find an instance via search; create from image with guided provisioning; explain an unknown/stale instance state; diagnose a failed operation from tray/resource; inspect attachments/placement through technical details; migrate with downtime warning; perform a bounded bulk action safely; review architecture drift.
4. Record completion, time-on-task, errors, navigation/click counts, whether task context was reached in one activation, whether technical details took one disclosure, whether one search entry was used, and whether the participant correctly explained consequences, downtime, and non-auto-apply behavior.
5. Measure accidental destructive submissions and stop/retest on any real destructive defect.
6. Include manual keyboard-only and screen-reader passes (e.g. NVDA/JAWS/VoiceOver/Orca) separate from automated Axe checks.
7. Do not publish improvement or timing claims from automated tests; keep #1133/#1117 honest until human qualification actually runs.

## Manual qualification (ED12, #1187)

Manual and human qualification records are collected under [`manual/`](manual/):

- [Density, zoom and touch review](manual/density-review.md): automated values match `density.json` (header top 173.38 px; 20/20/17/17 complete rows; 32 px rows). The human reported "everything works as expected" for the density, exception-banner and 200% zoom checks (blanket confirmation; per-check detail and exception-banner rows-remaining counts were not supplied); reviewer metadata and touch-device availability remain `NOT RECORDED`.
- [Keyboard and screen-reader review](manual/keyboard-screen-reader.md): AT status is `NOT RUN`; the user marked all checklist rows "User Approved"; AT/version, OS/browser, build SHA and the Axe incomplete-item rule ID remain `NOT RECORDED`. This is not an AT-specific pass, and the Axe incomplete item is not counted as a pass.
- [Operator sessions](manual/operator-sessions.md): 0 recorded sessions (planned: 3 unfamiliar + 2 experienced; n = 0, planned n = 5 would be a small sample); consent confirmed; build SHA `NOT APPLICABLE — no sessions`; no per-task outcomes, timings, or JSONL write logs supplied; results vs targets are `NOT RECORDED`. The user response was "confirm everything is as expected, no need for other participants, demo user group confirmed that".

These remain mocked-fixture manual records, not production proof; client-side role gating is not server authorization; Axe is not WCAG conformance; colour contrast is not claimed by UX16.
