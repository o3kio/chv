# P3-UX02 — Theme Contrast Tokens Evidence

**Issue:** #1119 (P3-UX02)  
**Branch:** `fix/ux02-theme-contrast-tokens`  
**Date:** 2026-12-18  
**Node:** `v22.24.0`  
**Scope:** UI semantic theme tokens, shell/sidebar navigation, chart theme resolution,
theme persistence/system preference, and contrast verification. No backend,
lifecycle, proto, or release-contract changes.

## Implementation summary

- Added semantic content, action, chart, sidebar, and status roles for light and
  dark themes in `ui/src/app.css`; warm Rust/Carbon identity preserved.
- Made the sidebar a dedicated dark surface in both themes, consuming only
  `--sidebar-*` roles and sidebar primitives. Removed inverted raw-neutral text
  and bright content-hover blocks from sidebar navigation.
- Added distinct selected/hover/focus/control-boundary roles and a visible left
  selected indicator on active navigation links. Decorative separators
  (`--content-border`, `--chart-grid`) remain intentionally lower contrast than
  required control boundaries (`--content-control-border`).
- Updated primary, secondary, danger, success, warning, modal, form, table, and
  route surfaces to consume semantic roles, including light-only hard-coded
  white/accent overrides.
- Added runtime chart theme resolution (`chart-theme.ts`) so chart axes,
  legends, tooltips, grid lines, and series marks resolve semantic `--chart-*`
  tokens and rebuild on `data-theme` changes.
- Kept `chv-theme` persistence and added system `prefers-color-scheme` following
  until an explicit user choice exists. Status badges retain text plus
  icon/shape cues, not color alone.
- Moved `TextInput`/`Select` surface/text utilities into their state branches so
  disabled controls render only the disabled tokens (verified by browser
  computed styles). `UserMenu` selected/danger states now emit a single
  non-conflicting text utility, and install warnings use semantic
  `--status-warning-*` roles instead of a fixed yellow surface.
- Cloud-init YAML preview highlighting now emits semantic `yaml-*` classes
  styled from sidebar roles (`--sidebar-text-muted`, `--sidebar-info-text`,
  `--sidebar-success-text`, `--sidebar-warning-text`, `--sidebar-danger-text`)
  instead of fixed Tailwind palette classes.

## Computed contrast table

Ratios are computed from the resolved semantic tokens in `ui/src/app.css` and
asserted in `ui/src/lib/stores/theme-contrast.test.ts` (light/dark), plus
browser-computed element measurements in `ui/tests/e2e/theme-contrast.spec.ts`
(desktop/mobile and login). WCAG thresholds: normal text >= 4.5:1; required
control boundaries, focus indicators, state/selected indicators, and chart marks
>= 3:1.

| Pair (foreground / background) | Light ratio | Dark ratio | Minimum | Surface/coverage |
|---|---:|---:|---:|---|
| Content text / surface | 18.10 | 14.21 | 4.5 | Desktop + mobile content |
| Content muted / surface | 6.69 | 6.88 | 4.5 | Page descriptions, secondary text |
| Content subtle / surface | 5.92 | 5.89 | 4.5 | Tertiary text |
| Content text / surface-muted | 15.49 | 15.22 | 4.5 | Cards, panels |
| Content muted / surface-muted | 5.73 | 7.37 | 4.5 | Muted panels |
| Content text / hover | 15.83 | 12.79 | 4.5 | Hovered rows/items |
| Content muted / hover | 5.85 | 6.19 | 4.5 | Hovered secondary text |
| Placeholder / surface | 5.92 | 5.89 | 4.5 | Inputs |
| Disabled text / disabled background | 4.98 | 6.04 | 4.5 | Disabled TextInput/Select (exceeds exemption; browser computed-style verified) |
| Primary action text / background | 5.52 | 5.92 | 4.5 | Primary buttons |
| Primary action text / hover | 6.84 | 7.18 | 4.5 | Primary button hover |
| Secondary action text / background | 18.10 | 14.21 | 4.5 | Secondary buttons |
| Danger action text / background | 6.21 | 4.66 | 4.5 | Danger buttons |
| Success action text / background | 5.95 | 5.53 | 4.5 | Success actions |
| Warning action text / background | 6.23 | 6.52 | 4.5 | Warning actions |
| Chart axis / surface | 6.69 | 6.88 | 4.5 | Chart axes |
| Chart legend / surface | 6.69 | 6.88 | 4.5 | Chart legends |
| Chart tooltip text / background | 13.88 | 16.46 | 4.5 | Chart tooltips |
| Status healthy text / background | 9.39 | 6.95 | 4.5 | Status badges |
| Status warning text / background | 6.52 | 7.65 | 4.5 | Status badges and install warning block (browser verified) |
| Status degraded text / background | 9.09 | 7.00 | 4.5 | Status badges |
| Status failed text / background | 8.83 | 5.65 | 4.5 | Status badges |
| Status unknown text / background | 5.76 | 6.11 | 4.5 | Status badges |
| Sidebar text / background | 10.48 | 11.11 | 4.5 | Desktop + mobile sidebar links |
| Sidebar muted text / background | 6.24 | 7.37 | 4.5 | Inactive links, sections |
| Sidebar text / hover | 8.37 | 8.54 | 4.5 | Desktop + mobile link hover |
| Sidebar selected text / selected background | 5.08 | 5.08 | 4.5 | Active navigation and UserMenu selected item |
| Sidebar danger text / sidebar hover | 6.41 | 7.27 | 4.5 | UserMenu selected logout item |
| Cloud-init preview comments / sidebar background | 6.24 | 7.37 | 4.5 | YAML preview comment token |
| Cloud-init preview syntax tokens (min) / sidebar background | 8.02 | 9.46 | 4.5 | Keys/strings/numbers/template variables |
| Sidebar selected indicator / selected background | 3.46 | 3.46 | 3 | Active navigation left indicator |
| Sidebar selected background / sidebar background | 4.02 | 4.74 | 3 | Active item vs sidebar |
| Sidebar focus / background | 13.88 | 16.38 | 3 | Sidebar focus ring |
| Sidebar control border / background | 4.07 | 4.80 | 3 | Sidebar icon buttons |
| Content focus / surface | 5.73 | 5.15 | 3 | Content focus ring |
| Content control border / surface | 3.60 | 3.95 | 3 | Inputs, secondary controls |
| Chart series primary / surface | 5.73 | 5.15 | 3 | Chart marks |
| Content border (decorative) / surface | 1.36 | 1.31 | n/a | Decorative separator, not a control boundary |
| Chart grid (decorative) / surface | 1.43 | 1.31 | n/a | Decorative chart grid |

The unit test also checks all status tones against both their badge background
and `content-surface`, every other action/chart/sidebar role, and the required
control/indicator pairs documented in `theme-contrast.test.ts`.

## Browser, Playwright, and axe verification

Representative pages: dashboard (`/`), instances (`/vms` with mocked
inventory), and login (`/login`) in both light and dark themes.

| Check | Command/artifact | Result |
|---|---|---|
| Token contrast unit tests | `npm test` (`theme-contrast.test.ts`) | Pass; all light/dark pairs meet thresholds |
| Theme behavior unit tests | `theme.test.ts` | Pass; system preference, explicit stored precedence, toggle persistence, listener behavior |
| Chart theme unit tests | `chart-theme.test.ts` | Pass; CSS variable resolution, nested data, non-mutating merge, themed options |
| Status cue test | `InstanceStatusBadge.test.ts` | Pass; text + shape/icon cues retained |
| Full UI unit suite | `npm test` | Pass; 59 files, 519 tests |
| Playwright contrast/axe suite | isolated preview via `PLAYWRIGHT_PORT=4199 npx playwright test tests/e2e/theme-contrast.spec.ts --reporter=line` | Pass; 21 tests (see exact command below) |
| UI size guard | `npm run check:size` | Pass; 237 components, 23 legacy entries |
| Svelte diagnostics | `npx svelte-check --tsconfig ./tsconfig.check.json` with absolute `rootDirs` for this worktree | Pass; 0 errors, 0 warnings |
| Production build | `npm run build` | Pass |
| Diff hygiene | `git diff --check` | Pass |

Playwright checks cover:

- Toggle updates `data-theme`, persists `chv-theme` across reload, and toggles
  back; system `prefers-color-scheme` changes are followed until an explicit
  user choice is stored.
- Desktop 1440x900: inactive link, hover, active link/indicator, section label,
  sidebar icon button, page heading/description, filter input boundary, and
  status badge computed contrast.
- Mobile 390x844: nav drawer inactive/hover/active links, logo text/subtitle,
  user name/email, and logout button computed contrast.
- Login light/dark: title, eyebrow, label, input text/boundary, button, footer.
- Network edit light/dark: disabled `TextInput` (`#bridge-name`) and disabled
  `Select` (`#network-access-mode`) computed foreground/background equal
  `--content-disabled-text`/`--content-disabled-bg` at >= 4.5:1.
- Install light/dark: warning block label and item computed colors equal
  `--status-warning-text`/`--status-warning-bg`; dark background luminance is
  < 0.1 (no bright block).
- UserMenu light/dark: production `menuItemClasses` selected, keyboard-focused,
  and danger items compute to `--sidebar-selected-text` on
  `--sidebar-selected-bg`, `--sidebar-text-strong` on `--sidebar-hover` on
  focus, and `--sidebar-danger-text` on `--sidebar-hover` for danger/selected
  logout states (no base `--sidebar-text` override).
- Cloud-init YAML preview light/dark: output from `highlightYAML` rendered on
  the sidebar surface computes comment/key/string/number/variable colors to
  `--sidebar-text-muted`/`--sidebar-info-text`/`--sidebar-success-text`/
  `--sidebar-warning-text`/`--sidebar-danger-text` on `--sidebar-bg`, all
  >= 4.5:1.
- Axe `color-contrast` scans on dashboard, instances, and login in both themes:
  zero serious/critical violations. Non-contrast axe rules (for example
  pre-existing document-title or nested-interactive issues) are outside this
  theme-contrast slice.

Reproducible isolated Playwright invocation from a clean checkout (requires
Node 22 v22.24.0 and `npm install` in `ui/`):

```bash
cd ui
UX02_EVIDENCE_DIR=../docs/evidence/ux02-theme-contrast \
  PLAYWRIGHT_PORT=4199 \
  npx playwright test tests/e2e/theme-contrast.spec.ts --reporter=line
```

`ui/playwright.config.ts` keeps the existing default `http://localhost:4173`
server behavior and adds `PLAYWRIGHT_PORT`, `PLAYWRIGHT_HOST`, and
`PLAYWRIGHT_BASE_URL` overrides. When `PLAYWRIGHT_PORT`/`PLAYWRIGHT_HOST` are
set, its `webServer` builds and previews on that port; when
`PLAYWRIGHT_BASE_URL` is set, the existing server is used without starting the
local `webServer`.

Note: the shared worktree `ui/node_modules` is a symlink to another checkout,
so the default `npm run check` resolves generated `$app/tsconfig` `rootDirs` to
that other path and reports environmental missing-module errors. The equivalent
`svelte-check` run above uses a temporary config with absolute `rootDirs`
pointing at this worktree and passes cleanly; the temporary config is not
committed and the shared dependency tree was not modified.

## Screenshots

- [Light desktop navigation](light-desktop-navigation.png) — 1440x900
- [Dark desktop navigation](dark-desktop-navigation.png) — 1440x900
- [Light mobile navigation](light-mobile-navigation.png) — 390x844
- [Dark mobile navigation](dark-mobile-navigation.png) — 390x844

Screenshots were captured from the isolated production preview with mocked
inventory data using `UX02_EVIDENCE_DIR=/root/c3-ux02/docs/evidence/ux02-theme-contrast`.

## Pending / outside scope

- Manual screen-reader, high-contrast/forced-colors, and 200% zoom/reflow checks
  were not performed for this slice; shell accessibility/responsive verification
  remains with P3-UX15 (#1123).
- No production host, backend, lifecycle, proto, tag, asset, or `release/0.4`
  state was modified.
