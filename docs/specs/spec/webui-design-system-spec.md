# WebUI Design System Spec

> **Status:** Aligned 2026-12-18 (P3-UX01) with
> [ADR-043 WebUI Product Principles](../adr/043-webui-product-principles.md),
> [ADR-047 WebUI Design System Direction](../adr/047-webui-design-system-direction.md),
> [ADR-048 Revised WebUI Navigation Model](../adr/048-webui-navigation-revised.md),
> [`left-panel-redesign-spec.md`](../left-panel-redesign-spec.md), and
> [`webui-information-architecture.md`](webui-information-architecture.md).
> **Token source of truth:** [`ui/src/app.css`](../../../ui/src/app.css).
> Operator vocabulary source of truth:
> [`ui/src/lib/shell/operator-vocabulary.ts`](../../../ui/src/lib/shell/operator-vocabulary.ts).
> Root [`DESIGN.md`](../../../DESIGN.md) carries the fuller visual reference.

## Design goals
- fast scanning and low ambiguity
- enterprise-serious, operationally trustworthy tone
- light mode first with dark-mode token overrides (`[data-theme="dark"]`)
- warm earthy palette and border-first surfaces, minimal decorative glow
- high information density where needed, never visually noisy (ADR-047)
- excellent table/detail workflows with clear action states and warnings
- command/result visibility prioritized over decoration
- progressive depth: overview → operational detail → expert detail (ADR-043)

## Typography
- Component/body typography uses `--chv-font-sans` (IBM Plex Sans when locally
  installed, otherwise OS-native sans fallback) and `--chv-font-mono`
  (IBM Plex Mono local-first fallback) for IDs, IPs, sizes, and terminal/log
  data. No external font CDN.
- Tailwind `@theme` also declares `--font-sans: Roboto, system-ui, sans-serif`
  and `--font-mono: Roboto Mono, ui-monospace, SFMono-Regular, monospace` for
  Tailwind font utilities; `body`/components explicitly use `--chv-font-*`.
- Type scale tokens in `ui/src/app.css`:

| Token | Value | Pixels | Usage |
|-------|-------|--------|-------|
| `--chv-text-xs` | 0.6875rem | 11px | Labels, timestamps, metadata, section eyebrows |
| `--chv-text-sm` | 0.8125rem | 13px | Secondary text, table data, captions |
| `--chv-text-base` | 0.875rem | 14px | Primary body text |
| `--chv-text-lg` | 1rem | 16px | Section subheadings |
| `--chv-text-xl` | 1.125rem | 18px | Card titles |
| `--chv-text-2xl` | 1.5rem | 24px | Section headers |
| `--chv-text-3xl` | 1.75rem | 28px | Page titles (h1) |

- Headings use semibold/bold; do not use uppercase tracking as a substitute for
  clear label wording. Uppercase small labels are supporting metadata only.

## Color and surfaces
- Warm neutral scale: `--chv-color-neutral-50 #f4f1ea`, `100 #e0ddd5`,
  `200 #c7c4bc`, `300 #aead9f`, `400 #8d8d81`, `500 #6f6f61`, `600 #525252`,
  `700 #393939`, `800 #262626`, `900 #161616`.
- Shell surfaces: `--shell-bg #f9f5ee`, `--shell-surface #ffffff`,
  `--shell-surface-muted #f1ede4`, `--shell-line #e0ddd5`,
  `--shell-line-strong #8d8d8d`, `--shell-text #161616`,
  `--shell-text-secondary #525252`, `--shell-text-muted #6f6f61`,
  `--shell-accent #8f5a2a`, `--shell-accent-soft #f5eadc`.
- Primary/semantic: primary `#8f5a2a`, success `#3f6b45`, warning `#9a6a1f`,
  danger `#9b4338`, info `#49627d`; light/dark variants live in `ui/src/app.css`.
- Border-first surfaces and restrained accent usage. No decorative glows,
  gradients, or ornamental page-health badges.
- Dark mode overrides the same tokens under `[data-theme="dark"]`; do not
  hardcode light-theme values in components.

## Density and spacing
- Spacing tokens are `--space-1` 0.25rem (4px), `--space-2` 0.5rem (8px),
  `--space-3` 0.75rem (12px), `--space-4` 1rem (16px), `--space-5` 1.25rem
  (20px), `--space-6` 1.5rem (24px). Components should use these tokens or
  Tailwind-equivalent steps rather than inventing new scale values.
- Shell layout tokens: `--sidebar-width: 248px`, `--inspector-width: 320px`,
  `--header-height: 40px`.
- Density is comfortable-compact: tables and detail grids prioritize scanning;
  cards use roughly 16px padding and tables roughly 8px × 16px cells unless a
  compact legacy surface specifies otherwise.
- Radii are `--radius-xs` 2px, `--radius-sm` 4px, `--radius-md` 6px, and
  `--radius-full` 9999px. Shadows are `--chv-shadow-sm/md/lg` plus
  `--shadow-glow-primary/success`; glow is restrained and never carries state
  meaning alone.
- Motion uses `--duration-fast` 150ms (hover/button), `--duration-normal`
  250ms (modal/surface), and `--ease-default`; respect `prefers-reduced-motion`
  (collapses transitions to 0.01ms).

## Severity and status semantics
Resource health/status uses `healthy`, `warning`, `degraded`, `failed`, and
`unknown`. Color is paired with text/icon; never color-only.

| State | Background token | Border | Text token | Light values |
|-------|------------------|--------|------------|--------------|
| Healthy | `--status-healthy-bg` | `--status-healthy-border` | `--status-healthy-text` | `#edf4ee` / `rgba(63,107,69,.18)` / `#27462d` |
| Warning | `--status-warning-bg` | `--status-warning-border` | `--status-warning-text` | `#f8efd9` / `rgba(154,106,31,.18)` / `#744d0f` |
| Degraded | `--status-degraded-bg` | `--status-degraded-border` | `--status-degraded-text` | `#edf1f6` / `rgba(73,98,125,.18)` / `#304255` |
| Failed | `--status-failed-bg` | `--status-failed-border` | `--status-failed-text` | `#faece8` / `rgba(155,67,56,.18)` / `#6e2d25` |
| Unknown | `--status-unknown-bg` | `--status-unknown-border` | `--status-unknown-text` | `#e0ddd5` / `rgba(111,111,97,.18)` / `#525252` |

Dark-theme values are defined under `[data-theme="dark"]` in `ui/src/app.css`.
Status shown in headers or summaries must be backed by data; an unobserved state
is `unknown`, never `stopped`. Desired/control-plane projection and observed
state stay explicitly distinguished (#799).

## Core components
- app shell (left panel, header, content, optional inspector)
- left navigation (Design, Overview, Resources tree, Global links, search)
- page header with eyebrow/title/description/actions (no ornamental badges)
- section cards, summary cards, metric tiles
- data tables, filter bars, empty states, skeleton loading states
- side panels / drawers, command palette/search
- modal confirmation dialogs, inline banners
- task timeline, event timeline, alert delivery records
- status indicators/badges derived from data

## Progressive disclosure
- **Overview**: plain-language reported state, active tasks, alerts needing
  attention. Aggregate CPU/memory/storage usage is not emitted by the
  control-plane overview response and is not shown. No expert-only identifiers
  or raw flags.
- **Operational detail**: placement, state, capacity vs allocation vs usage,
  public exposure, retention/downtime/irreversibility consequences, safe actions.
- **Expert detail**: stable IDs, backend/storage class, placement policy and
  inheritance, hypervisor overrides, diagnostics, technical fields. Expert
  terms (KVM, VXLAN, Landlock, backend class, placement policy, qcow2) stay
  accessible here or as secondary descriptions.
- Never hide downtime, public exposure, data retention, data loss, or other
  decision-critical consequences behind a disclosure toggle.

## Copy and operator vocabulary
- Use the glossary in `ui/src/lib/shell/operator-vocabulary.ts`: Cloud, Host,
  Instance, Volume, Network, Image, Task, Event, Alert. Preserve API/URL
  identifiers (`/nodes`, `/vms`, `/clusters`, `/volumes`, etc.).
- Search accepts legacy synonyms (`vm`/`workload` → Instances, `node`/`server`
  → Hosts, `cluster` → Clouds, `storage`/`disk` → Volumes).
- Route compatibility is deliberate: `/storage` → `/volumes`, `/templates` →
  `/images`, `/observability`/`/overview` → `/` are 307 redirects, and
  `/operations` → `/tasks` plus `/operations/{id}` → `/tasks/{id}` keep legacy
  operation links bookmark-compatible with the canonical task routes (with the
  `/operations` app-shell metadata alias retained); `/quotas` remains the
  quota-usage page under Settings, linked from the Settings Administration area
  and command search (not a redirect to `/settings`).
- Tasks are mutation operations; Events are audit records. Do not use the terms
  interchangeably. Tasks surface Requested by, scope, duration, and failures.
- Volumes are not a storage-pool catalog. Explain storage class/backend class
  without inventing a pool inventory.
- Prefer familiar labels and plain sentences; keep expert terminology as
  secondary detail when it adds precision.

## Metric labels and units
Use explicit units and scope, and never mislabel allocation as usage:

| Concept | Label | Meaning / unit rule |
|---------|-------|---------------------|
| Instance CPU size | `vCPUs` | Requested/allocated configuration, not CPU usage |
| Instance memory size | `Allocated memory` | Requested/allocated memory (unit shown as reported, e.g. MB/GiB) |
| Host capacity | `CPU capacity` / `Memory capacity` | Host-reported total capacity; scope = that host |
| Host/instance load | `CPU usage` / `Memory usage` | Reported/measured usage; distinguish from allocation and capacity |
| Storage usage | `Storage usage` | Reported usage; never a storage-pool catalog |
| Storage capacity | `Storage capacity` | Capacity denominator with unit |
| Quota values | `Instances`, `vCPUs`, `Memory (GB)`, `Storage (GB)`, `Networks` | State usage against quota explicitly |
| Task actor | `Requested by` | Actor recorded on the task |
| Task timing | `Started`, `Duration` | ISO/relative time and duration as reported, never invented |
| Volume/instance identifiers | `ID` / `Host ID` / `Instance ID` | Monospace, stable identifier in detail views |

Host lists and host detail use `CPU capacity`, `Memory capacity`, and
`Storage capacity` for host-reported totals. Verify whether a field is
allocation, usage, or capacity in the API/backend model before renaming it; do
not call allocated vCPU counts "CPU usage".

## Action labels and capability presentation
- Use familiar verbs from `ACTION_LABELS`: Create instance, Migrate instance,
  Delete instance, Create volume, Create network, Import image, Create template,
  Add cloud-init script, Enter maintenance, Exit maintenance, Drain host, Pause
  scheduling, Resume scheduling, Remove host, Adjust quota, Refresh, View tasks,
  View events.
- Unsupported capabilities are clearly unavailable with a reason (`Not
  available in this release`, `Rename is not yet supported`) and render no fake
  success, progress, or disabled-without-explanation controls.
- Dangerous/irreversible actions require explicit confirmation; deletion must
  show irreversibility and affected resources. Migration copy must state
  downtime/pause-first consequences and unreachable periods truthfully.
- All UI mutations use `mutateWithRefresh()`; pages never call `refreshAll()` or
  `invalidatePattern()` directly (ADR-046). Long-running actions surface a task
  reference with real status rather than optimistic progress.

## Important interaction rules
- destructive actions need explicit confirmation
- long-running actions open task references immediately
- filters persist per page where sensible
- bulk actions are gated carefully
- no silent success on asynchronous actions
- disabled actions state why they are unavailable
- page dimensions stay within the Svelte component size guard (under ~300 lines
  unless explicitly ratcheted legacy)

## Copy review scope (P3-UX01)
Representative operator copy reviewed against this spec:
- **Overview**: Summary, Needs attention, Active tasks; host reporting, instance
  state, observed versus desired state. Overview metrics only use fields
  returned by the overview endpoint; aggregate CPU, memory, and storage usage
  cards and a Resource usage pressure panel are not rendered.
- **Hosts**: host inventory, readiness/maintenance/version skew, capacity labels.
- **Instances**: creation/review forms, power/migrate actions, summary metrics
  (vCPUs, allocated memory, CPU usage), support rail/expert detail, delete and
  power-off confirmations.
- **Tasks**: mutation-operation description, Requested by, duration, failure
  code/message; distinct from Events audit copies.
- **Migration**: "Target host", pause-first/downtime warning text, migration
  button labels; warning semantics preserved.
- **Architecture Designer**: current inventory/host inventory wording, palette
  and inspector labels (instances, storage backends), validation/plan/drift/run
  panels; no stale phase wording or invented live telemetry.
