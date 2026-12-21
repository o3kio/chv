# WebUI UX qualification evidence gallery

> **Scope caveat:** every screenshot on this page is an actual captured PNG from
> the automated P4-UX16 / #1133 qualification harness. The run uses a
> deterministic Playwright-routed mocked BFF/API fixture against a local preview
> build; it does **not** exercise a live control plane, agent, or Cloud
> Hypervisor host. These captures are **not production proof**, **not a human
> usability study**, and **not WCAG conformance evidence**. Manual #1123
> (UX15) and #1133 (UX16) keyboard, screen-reader, and human-study evidence
> remain **PENDING — NOT RUN**. Color contrast is explicitly **not qualified**
> here; it is owned by UX02 / #1119.

This page curates selected captures for documentation and review. The complete
machine-derived record, density measurements, and all 42 verified captures are
in [`evidence.md`](evidence.md), [`results.json`](results.json),
[`density.json`](density.json), [`density-baseline.json`](density-baseline.json),
[`journeys/`](journeys/), and [`screenshots/`](screenshots/).

## Tested commit, tools, and reproduction

| Field | Value |
|---|---|
| Tested commit | `a0213ef05eeb1569b35625ad463e239b7fc00b2e` — `fix(ui): finish epic 1175 review and qualification pipeline` |
| Worktree state at runner start | Clean (`worktreeCleanAtStart: true`, no dirty entries) |
| Run timestamp (UTC) | 2026-12-21T20:07:12.639Z to 2026-12-21T20:08:35.626Z |
| Node.js / npm | `v22.24.0` / `10.9.9` (Linux x64) |
| Playwright / Chromium | Playwright `1.66.0` / Chrome for Testing `160.0.8195.19` |
| Automated journeys | **12/12 passed**; Playwright 58.68 s, full runner 82.99 s |
| Consequence checklist | 22 passed, 0 observed-unresolved, 0 blocked, 1 pending |
| Screenshot verification | **42/42 expected actual PNGs verified** by PNG signature and IHDR dimensions; 0 missing, 0 invalid, 0 dimension mismatches, 0 unreported, 0 blocked |
| Density verification | **4/4 measurements verified** at 1440×900 and 1280×800 in light/dark; table header 173.38 px with 20 complete rows at 1440×900, 17 at 1280×800 |

Commands run from the clean worktree:

```bash
export PATH=/tmp/opencode/node22/bin:$PATH
# ui/node_modules is a local, gitignored dependency install (npm ci/install)
node ui/scripts/ux16-qualification.mjs --port=4650 --out=docs/evidence/webui-ux
```

The runner builds the UI (`npm --prefix ui run build`), starts an isolated
preview server on port 4650, runs `tests/e2e/ux16-operator-qualification.spec.ts`
and then `tests/e2e/ux16-density.spec.ts` separately with `--workers=1`, and
verifies every reported screenshot on disk by decoding the PNG signature and
IHDR width/height against the expected viewport and recorded metadata, plus the
density JSON measurement count/content. It regenerates `results.json`,
`journeys/*.json`, `screenshots/*.png`, and `density.json`.

Recorded command steps for this run:

| Step | Command | Result | Duration |
|---|---|---|---|
| Build | `npm --prefix ui run build` | exit 0 | 13,953 ms |
| Preview | `npm --prefix ui run preview -- --port 4650 --host localhost` | ready HTTP 200 | 824 ms |
| Qualification | `ui/node_modules/.bin/playwright test tests/e2e/ux16-operator-qualification.spec.ts --reporter=json --workers=1` | exit 0, 12/12 passed | 59,113 ms |
| Density | `ui/node_modules/.bin/playwright test tests/e2e/ux16-density.spec.ts --reporter=json --workers=1` | exit 0, 2/2 passed | 9,032 ms |

## Fixture and mocked BFF scope

All journeys and screenshots share one deterministic fixture in
`ui/tests/e2e/ux16-qualification-fixtures.ts`:

- **Fixed clock:** `2026-12-20T12:00:00.000Z`.
- **Dataset:** 120 instances (`vm-001` … `vm-120`) across 3 pages of 50;
  4 hosts (`node-1`/`hv-01`, `node-2`/`hv-02`, `node-3`/`hv-stale`,
  `node-4`/`hv-unknown`); target instance `vm-047` `checkout-api-047` on
  `node-2` with 2 volumes, 2 NICs, 2 snapshots, and failed task
  `task-failed-047`; unobserved instance `vm-063` `ledger-worker-063` on
  `node-3`; deterministic tasks/events, drift report, and delayed/failed
  mutation gates.
- **Mocked transport:** all BFF/API responses are intercepted by Playwright
  routes in a local preview build. No live control plane, agent, Cloud
  Hypervisor host, or production service is contacted or mutated.
- **Role model:** the fixture sets the client-side `chv_role` cookie consumed
  by UI gating for `admin`, `operator`, and `viewer`. Mocked BFF responses are
  identical across roles; server-side authorization is **not** tested.
- **Capture settings:** viewports 1440×900, 1280×800, 1024×768, and 390×844 in
  light and dark themes, plus two 640×400 CSS px captures at 2× device pixel
  ratio with CDP screen 1280×800, emulating 1280×800 at 200% browser zoom.
  Screenshots use `animations: 'disabled'`. Runs are deterministic on the same
  host/fonts; PNG bytes can vary across environments or when UI code changes.

## Gallery

### Dashboard

The dashboard summarizes fleet state with truthful observed and desired counts,
a stale-data banner, a failed operation with sanitized diagnostic markers, and
the persistent task tray. The light and dark captures show the same fixture
state at 1440×900.

![Light dashboard at 1440x900 showing fleet counters, stale notice, failed StartVM operation, and task tray](screenshots/ux16-light-1440-dashboard.png)

*Light theme, 1440×900: 4 hosts, 87 observed running, 98 desired running, 9
without observation; failed `vm-047` `StartVM` with redacted markers and
one-click links to the instance and task.*

![Dark dashboard at 1440x900 showing fleet counters, stale notice, failed StartVM operation, and task tray](screenshots/ux16-dark-1440-dashboard.png)

*Dark theme, 1440×900: same deterministic fixture state as the light capture.*

### Instance inventory

The inventory shows 120 matching instances with truthful per-page summaries
(36 observed running, 40 desired running, 4 without observation on page 1 of 3)
and mixed power/health states, including `STOPPED (DESIRED)` and `FAILED`
rows.

![Light instance inventory at 1440x900 showing 120 matching instances and truthful page summary](screenshots/ux16-light-1440-instances.png)

*Light theme, 1440×900: page 1 of 3 with 120 matching instances, page-scoped
observed/desired counts, attention rail, and task tray. The table header starts
at 173.38 px with 20 complete unexpanded rows visible.*

![Dark instance inventory at 1440x900 showing the same inventory and page summary](screenshots/ux16-dark-1440-instances.png)

*Dark theme, 1440×900: inventory parity in the dark theme.*

![Narrow light instance inventory at 390x844 with filters collapsed and pager below](screenshots/ux16-light-390-instances.png)

*Light theme, 390×844: narrow inventory layout with the mobile header, stacked
summary cards, collapsed filter control, and the table beginning beneath it
with remaining rows and pager continuing below the fold.*

### Instance detail and technical details

Instance detail keeps desired versus observed state explicit and groups
attachments, interfaces, and recorded failures inside the single Technical
details disclosure. Recorded failure diagnostics are sanitized before display.

![Light instance detail at 1440x900 with technical details expanded](screenshots/ux16-light-1440-instance-detail.png)

*Light theme, 1440×900: `vm-047` `checkout-api-047` with the Technical details
disclosure expanded to show 2 volumes (`vda`, `vdb`), 2 NICs, host `node-2`,
and sanitized recorded-failure text.*

![Dark instance detail at 1440x900 with technical details expanded](screenshots/ux16-dark-1440-instance-detail.png)

*Dark theme, 1440×900: the same expanded Technical details state in dark
theme.*

![Narrow dark instance detail at 390x844 with technical details expanded](screenshots/ux16-dark-390-instance-detail.png)

*Dark theme, 390×844: narrow instance detail scrolled to the expanded Technical
details disclosure; volume and NIC rows wrap within the viewport.*

### Task detail

Task detail gives a canonical, deep-linkable record of a failed operation with
recorded code, sanitized diagnostic message, and related events.

![Light task detail at 1440x900 for failed StartVM task-failed-047](screenshots/ux16-light-1440-task-detail.png)

*Light theme, 1440×900: `task-failed-047` (`StartVM`, target
`checkout-api-047`) with `PLACEMENT_FAILED`, redacted diagnostic markers, and
related events.*

![Narrow dark task detail at 390x844 for failed StartVM task-failed-047](screenshots/ux16-dark-390-task-detail.png)

*Dark theme, 390×844: the same task detail in the narrow responsive layout.*

### Migrate dialog

The migration dialog states the full-transfer downtime, requires the
disabled-by-default pause-first checkbox, restricts targets to schedulable hosts
other than the current host, and keeps Migrate disabled until a target is
chosen.

![Light migrate dialog at 1440x900 over instance detail showing downtime warning and required pause-first option](screenshots/ux16-light-1440-migrate-dialog.png)

*Light theme, 1440×900: Migrate instance dialog for `checkout-api-047` on
`node-2`, showing stop-the-world migration guidance, the required Pause-first
checkbox, and the disabled Migrate button before target selection.*

![Light migrate dialog at 390x844 over instance detail showing the narrow modal layout](screenshots/ux16-light-390-migrate-dialog.png)

*Light theme, 390×844: the same migration dialog fits the narrow mobile
viewport.*

### Architecture drift panel

The Architecture Designer Drift tab distinguishes desired (applied) from
observed (runtime) state and presents drift as manual review, not automatic
reconciliation. The desktop captures show the Drift tab and the top of the
drift report; the two finding rows are asserted by the journey and sit below
the 1440×900 fold.

![Dark architecture drift tab at 1440x900 showing workflow guidance and drift report header](screenshots/ux16-dark-1440-drift-panel.png)

*Dark theme, 1440×900: Architecture Designer `arch-qual` Drift tab with the
workflow guidance and `CONFIGURATION DRIFT` `DRIFTED` header showing 2
findings; the finding rows continue below the fold.*

![Light architecture drift tab at 1440x900 showing workflow guidance and drift report header](screenshots/ux16-light-1440-drift-panel.png)

*Light theme, 1440×900: the same Drift tab state in light theme.*

### Narrow/mobile views and 200% zoom-equivalent

![Narrow light dashboard at 390x844 showing stacked fleet cards and mobile header](screenshots/ux16-light-390-dashboard.png)

*Light theme, 390×844: narrow dashboard with the mobile header, stacked fleet
counters, wrapped panel tabs, and the task tray.*

![Light dashboard at 640x400 CSS px with 2x device pixel ratio emulating 1280x800 at 200% browser zoom](screenshots/ux16-light-640-2x-dashboard.png)

*Light theme, 640×400 CSS px at 2× DPR with CDP screen 1280×800 (emulated
200% zoom of a 1280×800 viewport): dashboard capture with no page-level
horizontal overflow asserted.*

![Light instance detail at 640x400 CSS px with 2x device pixel ratio emulating 1280x800 at 200% browser zoom](screenshots/ux16-light-640-2x-instance-detail.png)

*Light theme, 640×400 CSS px at 2× DPR with CDP screen 1280×800 (emulated
200% zoom of a 1280×800 viewport): instance detail capture.*

## Non-claims and pending evidence

- **No production proof:** runs use mocked BFF/API routes in a preview build;
  no live control plane, agent, Cloud Hypervisor host, or server-side
  authorization enforcement is exercised.
- **No human usability evidence:** no participants have been recruited or run.
  Automated click, key-activation, and navigation counts are instrumentation,
  not human usability, comprehension, or time-on-task measurements.
- **Manual #1123 / #1133 accessibility evidence remains pending:** keyboard and
  screen-reader verification (for example NVDA/JAWS/VoiceOver/Orca) has not
  been run manually. Automated keyboard/focus checks do not replace it.
- **No WCAG conformance claim:** Axe checks exclude `color-contrast`, which is
  owned by UX02 / #1119 and is not qualified by UX16. One Axe `incomplete` item
  on task detail 1440 still requires manual review.
- **Reflow scope:** 11 checks asserted no page-level overflow: 390×844 and
  640×800 for `/`, `/vms`, `/vms/vm-047`, and `/tasks/task-failed-047`, plus
  three checks at 640×400 CSS px @ 2× DPR (CDP screen 1280×800, emulated 200%
  zoom) for `/`, `/vms`, and `/vms/vm-047` only (task detail was not part of
  the 2× DPR loop). The plain 640×800 checks are width/reflow checks, distinct
  from 200% zoom emulation. The Architecture Designer surface at 390px is not a
  reflow-qualified surface; its narrow capture remains part of the raw
  screenshot set only.
- **Issue status unchanged:** this gallery is documentation of existing
  automated evidence. It does not close or qualify #1117, #1123, or #1133.

See [`evidence.md`](evidence.md) for journey assertions, consequence checklist
entries, Axe/reflow details, density before/after measurements, baseline
attempt results, and the human usability protocol.
