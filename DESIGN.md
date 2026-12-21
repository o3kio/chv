# Design System — CHV (Cloud Hypervisor Virtualization Platform)

> **Accuracy:** Aligned 2026-12-18 (P3-UX01) with
> [ADR-043](docs/specs/adr/043-webui-product-principles.md),
> [ADR-047](docs/specs/adr/047-webui-design-system-direction.md),
> [ADR-048](docs/specs/adr/048-webui-navigation-revised.md),
> [`webui-design-system-spec.md`](docs/specs/spec/webui-design-system-spec.md),
> and [`webui-information-architecture.md`](docs/specs/spec/webui-information-architecture.md).
> **Token source of truth:** [`ui/src/app.css`](ui/src/app.css). Operator copy
> source of truth: [`ui/src/lib/shell/operator-vocabulary.ts`](ui/src/lib/shell/operator-vocabulary.ts).

## Product Context

**What this is:** A Linux-first, cloud-image-first virtualization platform for
sovereign private cloud and edge cloud environments. CHV provides API-driven VM
lifecycle management built on Cloud Hypervisor (the VMM).

**Who it's for:** DevOps engineers, SREs, infrastructure teams, and platform
engineers. They need on-premise or edge virtualization that feels like a modern
cloud provider.

**Space/industry:** Infrastructure/Virtualization — competing with VMware
vSphere, Proxmox VE, OpenStack.

**Project type:** Web-based management console (`/ui`) + CLI + API.

---

## Aesthetic Direction

**Direction:** Warm Earthy Enterprise Console ("Rust Carbon Cockpit")

A refined, warm-toned interface that signals "production-ready infrastructure"
without the cold sterility of legacy enterprise tools. The palette uses warm
browns, ambers, cream, and technical grays. Panels are border-first with minimal
glow and no decorative illustrations.

**Decoration level:** Minimal

Visual hierarchy comes from:

- clear border definitions using warm neutral tones
- semantic color coding for status (muted forest green / amber / terracotta)
- typography hierarchy and layout density
- data-backed state and task visibility, never ornamental page badges

**Mood:** Trustworthy, functional, grounded, operationally transparent.

---

## Typography

**Interface/body:** `--chv-font-sans` — bundled IBM Plex Sans Variable with a
generic sans-serif fallback. The WebUI renders consistently across operator
machines without an external CDN or an incidental host font installation.

**Data/tables/IDs:** `--chv-font-mono` — bundled IBM Plex Mono with a generic
monospace fallback, shared with Tailwind's `font-mono` utility.

**Tailwind `@theme` aliases:** `ui/src/app.css` maps `--font-sans` and
`--font-mono` to the same bundled families as `--chv-font-sans` and
`--chv-font-mono`. Utility classes and explicit design-system utilities
therefore render through one typography contract.

**Scale (from `ui/src/app.css`):**

| Token | Size | Pixels | Usage |
|-------|------|--------|-------|
| `--chv-text-xs` | 0.6875rem | 11px | Labels, timestamps, metadata |
| `--chv-text-sm` | 0.8125rem | 13px | Secondary text, table data |
| `--chv-text-base` | 0.875rem | 14px | Primary body text |
| `--chv-text-lg` | 1rem | 16px | Section subheadings |
| `--chv-text-xl` | 1.125rem | 18px | Card titles |
| `--chv-text-2xl` | 1.25rem | 20px | Page titles (h1) |
| `--chv-text-3xl` | 1.375rem | 22px | Large section titles |

**Weight usage:** 400 regular, 500 medium, 600 semibold, 700 bold (headings use
600). Small uppercase labels are supporting metadata; primary labels use normal
sentence case and familiar operator words.

---

## Color

Color carries meaning, not decoration. `ui/src/app.css` is authoritative for
every token and dark-mode override.

### Primary and semantic

| Role | CSS Variable | Light value | Usage |
|------|-------------|-------------|-------|
| Primary | `--color-primary` | `#8f5a2a` | Links, buttons, active states, focus rings |
| Primary hover | `--color-primary-hover` | `#9f6837` | Button hover |
| Primary active | `--color-primary-active` | `#76471f` | Button pressed |
| Primary light | `--color-primary-light` | `#f5eadc` | Subtle primary tint |
| Primary dark | `--color-primary-dark` | `#5e3513` | High-contrast primary text |
| Success | `--color-success` | `#3f6b45` | Running, healthy, online |
| Success light | `--color-success-light` | `#edf4ee` | Success tint |
| Warning | `--color-warning` | `#9a6a1f` | Warning, degraded, maintenance |
| Warning light | `--color-warning-light` | `#f8efd9` | Warning tint |
| Danger | `--color-danger` | `#9b4338` | Stopped, error, critical |
| Danger light | `--color-danger-light` | `#faece8` | Danger tint |
| Info | `--color-info` | `#49627d` | Informational states |
| Info light | `--color-info-light` | `#edf1f6` | Info tint |

`--color-accent: #9a6a1f` and `--color-accent-soft: #f0dfcb` are also defined;
prefer `--shell-accent` for interactive accents. RGB helpers
(`--color-primary-rgb`, etc.) support translucent tints.

### Neutral scale (technical grays)

| Token | Light hex | Usage |
|-------|-----------|-------|
| `--chv-color-neutral-50` | `#f4f1ea` | Lightest surface |
| `--chv-color-neutral-100` | `#e0ddd5` | Alternate rows, borders |
| `--chv-color-neutral-200` | `#c7c4bc` | Borders, dividers |
| `--chv-color-neutral-300` | `#aead9f` | Muted borders, disabled |
| `--chv-color-neutral-400` | `#8d8d81` | Placeholder, scrollbar |
| `--chv-color-neutral-500` | `#6f6f61` | Secondary text, labels |
| `--chv-color-neutral-600` | `#525252` | Muted text |
| `--chv-color-neutral-700` | `#393939` | Secondary headings |
| `--chv-color-neutral-800` | `#262626` | Primary text |
| `--chv-color-neutral-900` | `#161616` | Headings, highest contrast |

### Shell tokens (light)

| Token | Value | Usage |
|-------|-------|-------|
| `--shell-bg` | `#f9f5ee` | Application background |
| `--shell-surface` | `#ffffff` | Card/panel surfaces |
| `--shell-surface-muted` | `#f1ede4` | Muted/hover surfaces |
| `--shell-line` | `#e0ddd5` | Subtle borders |
| `--shell-line-strong` | `#8d8d8d` | Prominent borders |
| `--shell-text` | `#161616` | Body text |
| `--shell-text-secondary` | `#525252` | Secondary text |
| `--shell-text-muted` | `#6f6f61` | Muted text |
| `--shell-accent` | `#8f5a2a` | Interactive accent |
| `--shell-accent-soft` | `#f5eadc` | Soft accent tint |

`--bg-base`, `--bg-sidebar` (`#2d2926`), `--bg-surface`, `--bg-surface-muted`,
`--border-subtle`, `--border-strong`, and component aliases (`--color-ink`,
`--color-muted`, `--color-line`) map onto these tokens in `ui/src/app.css`.

### Status badge tokens

| State | Background | Border | Text |
|-------|-----------|--------|------|
| Healthy | `--status-healthy-bg` `#edf4ee` | `--status-healthy-border` `rgba(63,107,69,.18)` | `--status-healthy-text` `#27462d` |
| Warning | `--status-warning-bg` `#f8efd9` | `--status-warning-border` `rgba(154,106,31,.18)` | `--status-warning-text` `#744d0f` |
| Degraded | `--status-degraded-bg` `#edf1f6` | `--status-degraded-border` `rgba(73,98,125,.18)` | `--status-degraded-text` `#304255` |
| Failed | `--status-failed-bg` `#faece8` | `--status-failed-border` `rgba(155,67,56,.18)` | `--status-failed-text` `#6e2d25` |
| Unknown | `--status-unknown-bg` `#e0ddd5` | `--status-unknown-border` `rgba(111,111,97,.18)` | `--status-unknown-text` `#525252` |

Status is paired with text/icon, never color-only. Unknown/unobserved state must
not be rendered as stopped.

### Dark mode

`[data-theme="dark"]` in `ui/src/app.css` overrides the token set. Key values:

| Token | Dark value |
|-------|-----------|
| `--color-primary` | `#c4854e` |
| `--color-primary-hover` | `#d49560` |
| `--color-primary-light` | `#2d2318` |
| `--color-success` | `#5a9e62` |
| `--color-warning` | `#c4922e` |
| `--color-danger` | `#c46054` |
| `--color-info` | `#6a8cad` |
| `--bg-base` | `#1a1816` |
| `--bg-sidebar` | `#1e1c18` |
| `--bg-surface` | `#24221e` |
| `--bg-surface-muted` | `#1e1c18` |
| `--shell-surface` | `rgba(30, 28, 24, 0.96)` |
| `--shell-surface-muted` | `rgba(26, 24, 20, 0.96)` |
| `--shell-line` | `rgba(180, 160, 130, 0.12)` |
| `--shell-line-strong` | `rgba(180, 160, 130, 0.22)` |
| `--shell-text` | `#f0ebe3` |
| `--shell-text-secondary` | `#b5a998` |
| `--shell-text-muted` | `#7c7065` |
| `--shell-accent` | `#c4854e` |
| `--shell-accent-soft` | `#2d2318` |

Dark neutrals invert the scale (`50 #1a1816` … `900 #f5f2ec`); dark status tokens
are also overridden (`healthy #1a2e1c/#7cc485`, `warning #2d2410/#e0b050`,
`degraded #1a2230/#8ab0d0`, `failed #2d1a17/#e07a70`,
`unknown #2e2b24/#b5a998`). Do not hardcode light hexes in components.

---

## Spacing, Density, and Radius

**Base unit:** 4px (0.25rem). `ui/src/app.css` defines only:

| Token | Value | Pixels |
|-------|-------|--------|
| `--space-1` | 0.25rem | 4px |
| `--space-2` | 0.5rem | 8px |
| `--space-3` | 0.75rem | 12px |
| `--space-4` | 1rem | 16px |
| `--space-5` | 1.25rem | 20px |
| `--space-6` | 1.5rem | 24px |

**Density:** Comfortable-compact — denser than consumer SaaS, never cramped like
legacy enterprise panels. Tables and detail grids prioritize scanning; cards use
roughly 16px padding and tables roughly 8px × 16px cells unless a compact legacy
surface specifies otherwise. Component files stay under the ~300-line size
guard.

**Layout measurements (from `ui/src/app.css` / `AppShell.svelte`):**

- Left panel: `--sidebar-width: 248px`
- Optional inspector: `--inspector-width: 320px` (min 18rem, hides below ~1280px)
- Header: `--header-height: 40px`
- Content max-width: no `--content-max-width` token currently defined; page
  containers manage their own readable widths.

**Radii:**

| Token | Value | Usage |
|-------|-------|-------|
| `--radius-xs` | 2px | Small chips, compact controls |
| `--radius-sm` | 4px | Buttons, inputs, cards |
| `--radius-md` | 6px | Modals, larger panels |
| `--radius-full` | 9999px | Pills, status dots |

There are no `--radius-lg`/`--radius-xl` tokens in `ui/src/app.css`; use the
defined scale. Shadows are `--chv-shadow-sm`, `--chv-shadow-md`,
`--chv-shadow-lg`, plus `--shadow-glow-primary` and `--shadow-glow-success`
(restrained; never the sole carrier of meaning).

---

## Motion

**Approach:** Minimal-functional. `ui/src/app.css` defines:

| Token | Value | Usage |
|-------|-------|-------|
| `--duration-fast` | 150ms | Hovers, button states |
| `--duration-normal` | 250ms | Modal/surface transitions |
| `--ease-default` | `cubic-bezier(0.4, 0, 0.2, 1)` | Standard easing |

Rules:

- No page-load animations
- Data updates may subtle-highlight changed values
- Respect `prefers-reduced-motion`: all animation/transition durations collapse
  to 0.01ms (already enforced in `ui/src/app.css`)
- Prefer border/background transitions over glow or bouncing motion

---

## Layout and Navigation

**Approach:** Left panel + flexible content + optional right inspector (three-pane
when inspection is active).

```
┌─────────────┬──────────────────────────┬───────────────┐
│ Left panel  │      Content Area        │   Inspector   │
│   (248px)   │      (flexible)          │  (320px opt.) │
└─────────────┴──────────────────────────┴───────────────┘
```

**Left panel hierarchy (shipped):**

```
CHV / Control Plane
[ Search resources... ]
DESIGN
  Architecture Designer  /architectures/new
  Architectures          /architectures
OVERVIEW
  Overview               /
RESOURCES
  Default Cloud → Hosts → <host> → Instances
  Instances
GLOBAL
  Images, Networks, Volumes, Tasks, Events, Alerts, Settings
```

Maintenance (`/maintenance`) and Backups (`/backup-jobs`) are not current global
panel links. `/maintenance` is reachable only by direct URL or command search.
`/backup-jobs` renders a 501 capability-fence page stating that backup and
restore are not available in this release; it is not a reachable backup
workflow. `/quotas` is linked from the Settings Administration area and command
search. See [ADR-048](docs/specs/adr/048-webui-navigation-revised.md)
and [`left-panel-redesign-spec.md`](docs/specs/left-panel-redesign-spec.md).

**Content patterns:**

- Data tables with clear row hierarchy (legacy zebra striping may still appear;
  borders and hover states carry structure)
- Property grids (label | value) for resource detail
- Tabs for object detail views; only render tabs the page actually implements
- Summary/metric cards at the top of list and detail views, using explicit units
- Breadcrumbs (via page `parentHref`/shell metadata where available) use the
  operator vocabulary and legacy route aliases
- Command palette / search accepts legacy synonyms while routes stay stable

**Node/Host-scoped views:** host detail shows host-specific instances, metrics,
and configuration; host-scoped filtered lists are not implemented. Topology
canvas host actions open the global `/vms`, `/networks`, and `/volumes` lists,
and the topology selection panel opens global `/vms` and `/volumes`, without
host filter parameters, rather than non-existent host-scoped tree nodes.

---

## Components

### Page header and status

- Eyebrow (small, uppercase metadata), title, description, and optional actions.
- **No ornamental page-health badges** ("Operational", "Task-linked",
  "Policy-aware", etc.). Status shown in headers/lists must be data-backed or
  explicitly unknown.

### Buttons and action labels

- **Primary:** `--shell-accent` background, white text, `--radius-sm`
- **Secondary:** `--shell-surface` background, `--shell-text`, `--shell-line` border
- **Danger:** `--color-danger` for destructive actions
- **Sizes:** compact toolbar controls are 28–32px high; comfortable/coarse-pointer
  controls are at least 40px. Keep content padding compact, with visible focus and
  sufficient spacing between adjacent targets.
- **Transition:** `--duration-fast` with `--ease-default`
- Use familiar verbs from `ACTION_LABELS` in
  `ui/src/lib/shell/operator-vocabulary.ts`: Create instance, Migrate instance,
  Delete instance, Create volume, Create network, Import image, Create template,
  Add cloud-init script, Enter maintenance, Exit maintenance, Drain host, Pause
  scheduling, Resume scheduling, Remove host, Adjust quota, Refresh, View tasks,
  View events.
- Unsupported capabilities stay clearly unavailable with a reason ("Not
  available in this release", "Rename is not yet supported") and never fake
  success/progress. Destruction/migration confirmations state irreversible or
  downtime consequences explicitly.

### Data tables

- Header: `--chv-color-neutral-100` background with clear labels (sentence case
  preferred over ALL_CAPS platform jargon)
- Rows: `--shell-surface`, hover `--shell-surface-muted`
- Selected: `--color-primary-light`
- Status column: icon/badge plus text, never color-only
- Monospace (`--chv-font-mono`) for stable IDs, IPs, UUIDs, sizes where useful
- Numeric units and scope are explicit in headers or cells (vCPUs, allocated
  memory, CPU usage, capacity, GB/GiB)

### Forms

- Labels above inputs, sentence case, plain language; expert flags include
  technical descriptions and inheritance choices
- Section grouping with fieldsets where helpful
- Input borders `--shell-line` / `--chv-color-neutral-200`; focus `--color-primary`
  with visible `:focus-visible` outline (2px, offset 2px)
- Inputs inherit `--chv-font-sans`; size `--chv-text-sm`
- Validation messages state what is required in plain language
- All mutations use `mutateWithRefresh()`; no direct `refreshAll()` /
  `invalidatePattern()` in page components

### Status indicators and severity

| State | Visual | Color | Guidance |
|-------|--------|-------|----------|
| Observed Running | Filled Play triangle + accessible name | `--color-success` | Power observation only; distinct from the Start action and independent of health |
| Healthy | Health icon/badge + text | `--color-success` | Health signal only; never inferred from power |
| Warning | ▲ / badge + text | `--color-warning` (`#9a6a1f`) | Needs attention; not necessarily failed |
| Degraded | ● / badge + text | `--color-info` / degraded tokens | Partial/reduced operation |
| Failed / Error | ◼ / badge + text | `--color-danger` (`#9b4338`) | Reported failure |
| Stopped | Square + accessible name | neutral `--chv-color-neutral-400/500` | Observed power state |
| Unknown | ? / badge + text | unknown status tokens | Not observed / unavailable; never guess |

Severity vocabulary in copy: Healthy, Warning, Degraded, Failed, Unknown,
using reported state rather than invented metaphors.

### Metric labels and units

Verify the backend meaning before renaming: **allocation ≠ usage ≠ capacity**.

| Concept | Operator label | Rule |
|---------|----------------|------|
| Instance CPU configuration | `vCPUs` | Allocated/requested vCPUs, never "CPU usage" |
| Instance memory configuration | `Allocated memory` | Allocated/requested memory with explicit unit (e.g. MB/GiB) |
| Host total capacity | `CPU capacity` / `Memory capacity` | Host-reported capacity with host scope |
| Measured load | `CPU usage` / `Memory usage` | Reported/measured usage, separate from allocation and capacity |
| Storage usage | `Storage usage` | Reported usage, not a storage-pool catalog |
| Storage total | `Storage capacity` | Capacity denominator with unit |
| Quota values | `Instances`, `vCPUs`, `Memory (GB)`, `Storage (GB)`, `Networks` | Show usage against quota explicitly |
| Task actor | `Requested by` | Actor recorded on the task |
| Task timing | `Started`, `Duration` | Reported timestamps/duration only; never fabricate |
| Identifiers | `ID`, `Host ID`, `Instance ID` | Monospace, stable identifiers in detail views |

Host lists and host detail use `CPU capacity`, `Memory capacity`, and
`Storage capacity` for host-reported totals.

Dashboard panels use plain labels: Summary, Needs attention, Active tasks.
Overview renders only data-backed fields returned by the control plane
(reported host/instance state, alert counts, recent tasks); the BFF does not
report aggregate CPU, memory, or storage utilisation, so no usage cards or
Resource usage pressure panel are shown. Desired/control-plane projection and
observed state stay explicitly qualified (#799); an unobserved instance power
state stays `unknown`.

### Progressive disclosure

1. **Overview** — reported health/state, active tasks, alerts needing
   attention. Capacity/usage is only claimed where the control plane actually
   reports it. No expert-only IDs or flags.
2. **Operational detail** — state, placement, allocation vs usage vs capacity,
   public exposure, retention/downtime consequences, familiar safe actions.
3. **Expert detail** — stable IDs, backend/storage class, placement policy and
   inheritance, hypervisor overrides, diagnostics, raw technical fields. Expert
   terms (KVM, VXLAN, Landlock, backend class, placement policy, qcow2) remain
   accessible here or as secondary descriptions when technically useful.

Never hide downtime, public exposure, data retention, data loss, or irreversible
deletion consequences behind progressive disclosure.

### Operator copy and route compatibility

- Canonical glossary: Cloud, Host, Instance, Volume, Network, Image, Task,
  Event, Alert. API/URL identifiers stay stable (`/clusters`, `/nodes`, `/vms`,
  `/volumes`, etc.); search may accept legacy synonyms (`vm`, `node`,
  `cluster`, `storage`, etc.).
- Route compatibility distinguishes redirects from metadata aliases:
  `/storage` → `/volumes`, `/templates` → `/images`, and
  `/observability`/`/overview` → `/` are 307 redirects. `/operations` is an
  app-shell metadata alias for Tasks with no standalone route. `/quotas`
  remains the quota-usage page under Settings, linked from the Settings
  Administration area and command search (not a redirect to `/settings`).
- **Volumes are not a storage-pool catalog.** A Volume is a persistent block
  volume attached by volume ID; backend/storage-class concepts are secondary/
  expert detail. The phantom pool catalog was removed (#514) and `/storage`
  redirects to `/volumes` for bookmarks.
- **Tasks are mutation operations; Events are audit records.** Tasks show
  Requested by, scope, duration, status, failure code/message; Events are
  immutable records of what happened or was observed. Alerts own notification
  rules, acknowledgment, silence, and delivery records.
- Architecture Designer copy uses hosts, networks, storage backends
  (datastores), and instances; it compares desired topology against current
  inventory/host inventory, never fabricated live telemetry.

### Border radius

| Token | Value | Usage |
|-------|-------|-------|
| `--radius-xs` | 2px | Chips, compact controls |
| `--radius-sm` | 4px | Buttons, inputs, cards |
| `--radius-md` | 6px | Modals, larger cards |
| `--radius-full` | 9999px | Pills, badges |

---

## Data Visualization

No separate `--color-chart-*` tokens are currently defined in `ui/src/app.css`.
Use the semantic palette (`--color-primary`, `--color-info`, `--color-success`,
`--color-warning`, `--color-danger`) in order for multi-series charts and verify
contrast in both themes.

- Sparkline stroke: `var(--color-primary)`, stroke width 2px, optional soft fill
  using the same color at low opacity
- Grid lines: `var(--shell-line)`
- Axis labels: `var(--shell-text-secondary)`, `--chv-text-xs`
- Tooltip: `var(--shell-surface)` with `--shell-line-strong` and `--chv-shadow-md`
- Threshold lines: warning `var(--color-warning)` dashed, critical
  `var(--color-danger)` solid, target/SLA `var(--color-info)` dotted
- Charts label units/scope explicitly; never plot allocation and usage on the
  same unnamed axis

---

## Serial Console / Terminal

The serial console terminal always uses a dark rendering surface regardless of
app theme (from `VmConsole.svelte` / `console-session.svelte.ts`):

- Terminal container background: `#000000`, padding 0.5rem, height
  `min(54vh, 34rem)`, min-height 22rem
- Wrapper: `--shell-surface`, `--shell-line` border, `--radius-sm`
- xterm options: `fontSize: 13`, `fontFamily: --chv-font-mono`,
  `cursorBlink: true`, `scrollback: 10000`; foreground `#e0e0e0`, cursor
  `--shell-accent`, selection background `rgba(143, 90, 42, 0.22)`
- Toolbar (`VmConsoleToolbar.svelte`): `--shell-surface-muted` background,
  `--shell-line` bottom border, `--shell-text-secondary` text, toolbar buttons
  28px square with `--radius-xs`; hover uses `--shell-accent-soft` and
  `--shell-accent`
- Status dot: 8px, `--color-danger` disconnected, `--color-success` connected
- Error banner: `--color-danger-light` background, `--color-danger` border,
  `--color-danger-dark` text

---

## Toast / Notifications

`Toast.svelte` uses `.toast` with width 320px (max 100%), `--bg-surface`
background, `--border-strong` border, 0.75rem 1rem padding, and a 3px left
indicator. Indicators/icons are color-coded with semantic tokens:

- Success: `--color-success`
- Error: `--color-danger`
- Info: `--color-info`
- Default/neutral: `--chv-color-neutral-300`

Content uses `--chv-color-neutral-800` and 11px semibold text. Errors use
`role="alert"` with assertive live region; other toasts use polite behavior.

---

## RBAC UI States

CHV has three roles: `viewer` (read-only), `operator` (read+write), `admin`
(read+write+admin). The UI reflects what the current user can and cannot do.

### Permission-Gated UI Patterns

| Element | Viewer | Operator | Admin |
|---------|--------|----------|-------|
| Data tables | Full read access | Full read access | Full read access |
| Create buttons | Hidden | Visible | Visible |
| Delete buttons | Hidden | Visible | Visible |
| Mutation actions (start/stop/restart) | Hidden | Visible | Visible |
| Settings pages | Read-only view | Read-only view | Full access |
| User management (`/settings/users`) | Redirected to `/settings` | Redirected to `/settings` | Full access |
| API tokens page | Own tokens only | Own tokens only | All tokens |

### Visual Treatment for Disabled/Gated Elements

- **Hidden approach (default):** Don't render the button/action at all. Viewers
  see a clean read-only interface, not a field of disabled buttons.
- **Disabled approach (when context helps):** Show the element at reduced
  opacity with `cursor: not-allowed` and a clear reason (for example "Requires
  operator or admin role" or "Not available in this release"). Use when hiding
  would make the interface confusing, e.g. a settings form with mixed
  editability.
- **Role display:** Show the current role in the user menu using `--radius-full`
  and `--chv-text-xs`; semantic tokens per role (viewer neutral, operator
  `--color-info`, admin `--color-primary`).

### Server-Side Enforcement

Role checks happen server-side (BearerToken + require_operator_or_admin /
require_admin). UI patterns are progressive enhancement; a viewer who bypasses
the UI still receives a 403 from the API.

---

## Component Patterns

### Volume Detail and Modals

- Volumes use standard `InventoryTable`/property grids, not a storage-pool card
  catalog.
- Create/attach/resize modals state units explicitly (GiB for resize input, GB
  where API fields use `*_gb`), attach targets use Instance, and copy explains a
  volume is attached by volume ID rather than implying a pool catalog.
- Resize/attach/delete copy preserves consequence warnings and uses
  `mutateWithRefresh()`.

### Snapshot Panel

- `SectionCard` with `--radius-md` border; rows as property grid
- Inline icon actions at row end; restore disabled with reason when instance is
  running; delete uses `ConfirmDialog`

### Firewall Rules Table

- Standard `InventoryTable`; CIDR, protocol, and port in `--chv-font-mono`
- Action column: Allow (success) / Deny (danger)

### User Management Table

- Admin-only page (server-side gate + client redirect)
- Columns: Username, Display name, Role, Email, Last sign-in, actions
- Role displayed as a semantic pill badge; deletion requires confirmation and
  states permanence; delete audited in Events

### API Token Display

- Token shown once on creation in a `--chv-font-mono` read-only input
- Copy button with check feedback (~2s timeout)
- Token list shows SHA-256 prefix in `--chv-font-mono`
- Expiry relative time, warning color when near expiry

### Cloud-Init Editor

- Textarea with `--chv-font-mono`, plain YAML (no syntax highlighting)
- Min height 200px, resizable vertically; `--shell-line` border,
  `--color-primary` focus

### Monitoring Cards

- Monitoring health/guest agent/filesystems/processes use `SectionCard`
- Copy distinguishes monitoring availability from host/instance lifecycle: a
  monitoring outage does not imply instances/hosts are unhealthy
- Guest metrics are labelled as guest-reported; host-accounted metrics are
  labelled as host/VMM measurements

---

## Reference Implementations

**Primary inspiration:**

- VMware vSphere HTML5 Client (layout patterns, data density)
- Proxmox VE Web Interface (tree navigation, resource management)
- Windows Admin Center (three-pane layout)

**Anti-patterns to avoid:**

- AWS Console (too cluttered, information overload)
- Vercel Dashboard (too modern/spacious for infrastructure tooling)
- Generic SaaS dashboard aesthetics (cold blue palette, excessive whitespace)
- Excessive bright/saturated status colors
- Decorative page-health badges, fabricated telemetry, and jargon-first labels

---

## Usage Guidelines

**Always read this file and `ui/src/app.css` before making visual or UI
decisions.** All font choices, colors, spacing, and aesthetic direction are
defined here; tokens in `ui/src/app.css` are authoritative. Operator copy must
use the glossary in `ui/src/lib/shell/operator-vocabulary.ts` and the rules
above. Do not deviate without explicit user approval. In QA mode, flag any code
that doesn't match this design system.

---

## Decisions Log

| Date | Decision | Rationale |
|------|----------|-----------|
| 2024-04-05 | VMware/Proxmox style chosen | User explicitly requested enterprise credibility |
| 2024-04-05 | Light mode as default | Matches enterprise virtualization console conventions |
| 2024-04-05 | Three-pane layout | Industry standard for resource management |
| 2024-04-05 | Border-heavy UI | Clear separation between functional areas |
| 2026-04-10 | Host-scoped navigation | Multi-host support requires clear resource ownership in UI |
| 2026-04-10 | Tree navigation with host hierarchy | Proxmox-style datacenter → node → resource drill-down |
| 2026-04-19 | Warm earthy palette (#8f5a2a primary, cream neutrals) replaces cool blue | CSS implementation diverged; aligned docs to implementation |
| 2026-04-19 | Muted semantic colors replace saturated originals | Earthy palette requires desaturated status colors |
| 2026-04-20 | Dark mode tokens documented | CSS implementation existed; docs aligned |
| 2026-04-20 | Data visualization/toast/console/RBAC sections added | Document shipped patterns |
| 2026-10-03 | Accuracy pass on preview/toast/token drift | `docs/design-preview.html` removed; CSS changed after April alignment |
| 2026-06-13 | ADR-048 Cloud/Hosts/Instances taxonomy accepted | Operator-facing vocabulary over platform-engineer jargon |
| 2026-12-18 | P3-UX01 alignment: actual `app.css` tokens, operator glossary, progressive depth, Volumes vs pools, Tasks vs Events, action/metric/capability rules | Docs, UI copy, and shipped shell/design tokens were drifting; normalized to source of truth |
