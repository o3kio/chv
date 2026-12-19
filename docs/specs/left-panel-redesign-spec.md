# Left Panel Redesign Specification

> **Status (2026-12-18):** implemented and shipped, realigned with ADR-048 and P3-UX01. The WebUI left panel follows this specification's naming, routes, and instance action model. Host-scoped Networks/Storage/Images tree links did not ship: the tree shows only hosts and their instances, and host-scoped filtered list views are not implemented (topology actions open the global lists). The platform is named CHV; historical labels are retained only in the old-label rename table. Verified against the shipped shell in `ui/src/lib/components/shell/SidebarNav.svelte`, `NavInfrastructureTree.svelte`, `NavGlobalLinks.svelte`, `ui/src/lib/shell/app-shell.ts`, and `ui/src/lib/shell/operator-vocabulary.ts`.

## 1. Information Architecture

### Final Left Panel Hierarchy

```
CHV
Control Plane

[ Search resources... ]

DESIGN
  Architecture Designer
  Architectures

OVERVIEW
  Overview

RESOURCES
▾ Default Cloud
  ▾ Hosts
    ▾ <host-name>
      ▾ Instances
        ● <instance-name>  <STATUS>
  Instances

GLOBAL
  Images
  Networks
  Volumes
  Tasks
  Events
  Alerts
  Settings
```

Maintenance (`/maintenance`) and Backups (`/backup-jobs`) are not global
left-panel links in the current shell. `/maintenance` is reachable only by
direct URL or search (no in-app workflow link). `/backup-jobs` renders a 501
capability-fence page stating that backup and restore are not available in
this release; it is not a reachable backup workflow. `/quotas` is reachable
from the Settings Administration link and search.

### Naming Rules

| Old Label | New Label | Location |
|-----------|-----------|----------|
| Default-DC | Default Cloud | Infrastructure root |
| Nodes | Hosts | Infrastructure tree |
| Virtual Machines / VMs / workloads | Instances | Infrastructure tree + global |
| Network Fabric | Networks | Global nav |
| Storage Pools | Volumes | Global nav (#514: phantom pool catalog removed; a Volume is not a storage pool) |
| Image Library / Templates / Artifacts | Images | Global nav |
| Operation Pipeline | Tasks | Global nav |
| Incident Log | Events | Global nav |
| Fleet Overview / Saved Topologies | Overview / Architectures | Design + Overview groups |
| Data Protection | Backups | Capability-fence page (`/backup-jobs`), not a current global panel link; backup/restore not available in this release |
| Maintenance / Upgrades | — | Route (`/maintenance`), direct URL/search only, removed from left panel |

### Topology Objects vs Global Navigation

**Topology objects** (expandable tree nodes under Resources):
- Cloud
- Host
- Instance (nested under its host, plus a direct Instances link)

Networks, Volumes, and Images are global sections, not host-scoped tree nodes.
Host-scoped filtered list views are not implemented: `/vms`, `/networks`, and
`/volumes` show the global inventory, and host detail shows the instances
placed on that host.

**Global navigation entries** (flat links under GLOBAL):
- Images → `/images`
- Networks → `/networks`
- Volumes → `/volumes` [Corrected 2026-10-08, #514: was `/storage`; the nav was repointed when the phantom storage-pools catalog was removed — the `/storage` route redirects to `/volumes` for bookmarks]
- Tasks → `/tasks`
- Events → `/events`
- Alerts → `/alerts`
- Settings → `/settings`

### Route Mapping

| Object Type | Route Pattern |
|-------------|---------------|
| Overview / Cloud summary | `/` |
| Architecture Designer | `/architectures/new` |
| Architectures | `/architectures` |
| Host summary | `/nodes/{hostId}` |
| Instance summary | `/vms/{instanceId}` |
| Instance console | `/vms/{instanceId}?tab=console` |
| Global Images | `/images` (redirect alias `/templates`) |
| Global Networks | `/networks` |
| Global Volumes | `/volumes` (redirect alias `/storage`) |
| Global Tasks | `/tasks` (SvelteKit 307 redirects: `/operations` → `/tasks`, `/operations/{id}` → `/tasks/{id}`; app-shell metadata alias `/operations` retained) |
| Global Events | `/events` |
| Global Alerts | `/alerts` |
| Global Settings | `/settings` (`/quotas` remains the quota-usage page under Settings, linked from Settings → Administration) |
| Maintenance | `/maintenance` (direct URL/search only) |
| Global Backups | `/backup-jobs` (501 capability-fence page; backup/restore not available in this release) |

Topology canvas host context actions open the global `/vms`, `/networks`, and
`/volumes` pages, and the topology selection panel opens global `/vms` and
`/volumes`; neither applies a host filter because host-scoped filtered list
views did not ship. Host-scoped Images links did not ship either, and the left
tree itself shows only hosts and their instances.

## 2. Interaction Model

### Selection
- Single click on a tree node selects it and navigates to its summary route.
- Host rows expose a host-detail link (`/nodes/{hostId}`) separately from their expand/collapse button (#1120).
- Selected row has a left accent marker (2px solid `--color-primary`) and a tinted background (`rgba(var(--color-primary-rgb), 0.12)`).

### Search and Empty States (#1120)
- Infrastructure search matches host and instance names case-insensitively after trimming.
- A matching host exposes all of its children; a matching instance retains its (possibly differently named) host ancestor with only the matching children; unrelated branches are filtered out.
- While search is active, retained ancestor branches default to expanded so matches are visible. Search-time collapse is an explicit override for the current normalized query and does not mutate normal expansion; changing or clearing the query restores the user's normal expansion state.
- An Unassigned / Placement pending branch renders only when real unassigned inventory exists (missing or unknown placement); it is not synthesized for empty or failed inventories.
- Loading, failed inventory refresh, genuinely empty inventory, and no search matches are distinct states. "No hosts enrolled." is reserved for a successful, genuinely empty inventory; refresh failures keep the last loaded inventory visible with an error banner and retry action.

### Context Menu
- Right-click on an instance row opens a context menu at cursor position.
- Clicking the kebab (⋮) button on an instance row opens the same context menu; the kebab is keyboard-focusable, opens the menu with Enter/Space, and exposes `aria-expanded`.
- The menu moves focus to its first enabled action when opened and returns focus to the trigger when closed with Escape; ArrowUp/ArrowDown wrap across enabled actions (skipping disabled ones), Home/End jump to the first/last enabled action, and instance actions are reachable by keyboard and pointer, not context-menu-only.
- The menu closes on: click outside, Escape key, or selecting an action that navigates.

### Keyboard Navigation
- Arrow keys navigate expanded tree nodes (future enhancement; not required for MVP).
- Escape closes open context menus and dialogs.
- Tab navigates focusable elements inside dialogs.

### Hover Behavior
- Tree rows highlight on hover (`hover:bg-[var(--color-neutral-800)]`).
- Instance rows show a kebab button on hover/focus.

### Expand/Collapse Behavior
- Tree sections (Cloud → Hosts → Host → Instances) are individually expandable/collapsible via a dedicated control; host name links navigate without toggling.
- Chevron icon rotates to indicate state.
- Expansion state is local to the component (not persisted across sessions for MVP) and keyed by stable resource IDs so inventory refreshes do not collapse branches or lose focus.
- Default expansion: Cloud expanded, Hosts expanded, host branches expanded, Instances expanded.

## 3. Instance Operation Model

### Supported Actions

| Action | Behavior |
|--------|----------|
| Open | Navigate to instance summary (`/vms/{id}`) |
| Console | Navigate to instance console (`/vms/{id}?tab=console`) |
| Start | Call `mutateVm({ vm_id, action: 'start', force: false })` |
| Shutdown | Call `mutateVm({ vm_id, action: 'stop', force: false })` |
| Power Off | Call `mutateVm({ vm_id, action: 'stop', force: true })` |
| Restart | Call `mutateVm({ vm_id, action: 'restart', force: false })` |
| Rename | Placeholder — backend endpoint does not yet exist |
| Delete | Call `deleteVm({ vm_id, requested_by: 'webui' })` |

### State-Aware Action Rules

**RUNNING instance:**
- Open: enabled
- Console: enabled
- Start: disabled (reason: "Already running")
- Shutdown: enabled
- Power Off: enabled, dangerous
- Restart: enabled
- Rename: enabled
- Delete: enabled, dangerous

**STOPPED instance:**
- Open: enabled
- Console: disabled (reason: "Instance is stopped")
- Start: enabled
- Shutdown: disabled (reason: "Instance is stopped")
- Power Off: disabled (reason: "Instance is stopped")
- Restart: disabled (reason: "Instance is stopped")
- Rename: enabled
- Delete: enabled, dangerous

**ERROR instance:**
- Open: enabled
- Console: enabled if backend reports console available
- Start: disabled unless backend supports recovery
- Shutdown: disabled
- Power Off / Force Stop: enabled only if backend supports it
- Delete: enabled, dangerous

## 4. Delete Confirmation Behavior

- Delete must never happen directly from the context menu.
- A modal dialog is shown with:
  - Title: `Delete instance "{name}"?`
  - Body: "This permanently removes the instance configuration and selected related resources. This action cannot be undone."
  - Affected items list:
    - instance configuration
    - root disk
    - cloud-init disk
    - runtime state
  - Confirmation input: "To confirm, type the instance name."
  - Delete button disabled until typed text (trimmed) exactly matches instance name (case-sensitive).
  - Delete on Enter allowed only when button is enabled and focused.

## 5. Power Off Confirmation Behavior

- Power Off must require confirmation.
- A modal dialog is shown with:
  - Title: `Power off instance "{name}"?`
  - Body: "This is an immediate hard stop. It does not gracefully shut down the guest operating system and may cause data loss."
  - Confirm button labeled "Power Off" in warning style.
  - Cancel button present.

## 6. Visual Density Rules

- Tree row height: ~28–32px (`py-1.5` to `py-2`)
- Tree font size: 12–13px (`text-(length:--chv-text-sm)` which is 13px)
- Section labels: 10px uppercase bold (`text-[10px] font-bold uppercase`)
- Selected row: clear background tint + left accent marker
- Instance status: visible as text (e.g., "RUNNING", "STOPPED") next to the name, not color-only
- Kebab menu: exposed on hover/focus of instance rows

## 6a. Operator Vocabulary and Progressive Depth

Primary labels follow [`operator-vocabulary.ts`](../../ui/src/lib/shell/operator-vocabulary.ts)
and [ADR-048](adr/048-webui-navigation-revised.md): Cloud, Host, Instance, Volume,
Network, Image, Task, Event, Alert. Route identifiers stay legacy-compatible
(`/nodes`, `/vms`, `/clusters`, `/volumes`).

- Search accepts familiar/legacy synonyms: `vm`/`workload` → Instances,
  `node`/`server`/`hypervisor` → Hosts, `cluster`/`fabric`/`dc` → Clouds,
  `storage`/`disk` → Volumes. The complete glossary, including API identifiers
  and accepted synonyms, is in
  [`operator-vocabulary.ts`](../../ui/src/lib/shell/operator-vocabulary.ts) and
  mirrored in the ADR and information-architecture tables.
- Tasks are mutation operations; Events are immutable audit records. Copy must
  not use one as a synonym for the other.
- Volumes are persistent block volumes attached by volume ID, not a storage-pool
  catalog. Storage class/backend class concepts remain available as expert detail.
- Page headers show data-backed titles/descriptions/actions only; ornamental
  static badges ("Operational", "Task-linked") are not rendered.
- Overview → operational detail → expert detail is the depth order. Stable IDs,
  backend/storage class, placement policy/inheritance, diagnostics, and raw
  hypervisor fields belong in operational/expert detail, never the overview.
  Downtime, public exposure, data retention, and irreversible deletion warnings
  are never hidden behind progressive disclosure.
- Unsupported actions are clearly unavailable with a reason; they do not fake
  success or progress.

## 7. Backend Gaps

| Gap | Impact | Mitigation |
|-----|--------|------------|
| No rename endpoint | Rename action is always disabled | Action definition exposes `disabledReason` |
| No per-host resource nodes in the left tree and no host-scoped list filters | Left tree lists only hosts and their instances; `/vms`, `/networks`, and `/volumes` are global lists | Topology canvas host actions open the global Instances, Networks, and Volumes lists without host filter parameters; the selection panel opens global Instances and Volumes; host detail shows instances on that host; host-scoped Images did not ship |
| No explicit "error" state normalization | Error instance actions may be conservative | Treat unknown/error as stopped for action gating |

## 8. Acceptance Criteria

1. Left panel uses final naming: Cloud, Host, Instance, Volume, Network, Image, Task, Event, Alert, with legacy routes preserved.
2. Old unclear labels removed: Default-DC, Network Fabric, Operation Pipeline, Storage Pools, Property Mesh, Mutation Controls, Incident Log, Data Protection.
3. Infrastructure tree is topology-first (Cloud → Hosts → Host → Instances).
4. Instance rows show status in text, not only color.
5. Right-click on an instance opens a context menu.
6. Kebab menu opens the same context menu.
7. Actions are state-aware.
8. Delete is protected by typed instance-name confirmation.
9. Power Off has a warning confirmation.
10. No operational action silently succeeds without API integration.
11. Tests exist for state-aware actions and destructive confirmations.
12. UI remains visually consistent with current CHV design.
13. No fake production values introduced.
14. Code is clean, typed, and componentized.
15. Result is suitable for a serious infrastructure control plane.
