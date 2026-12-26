# WebUI Information Architecture

> **Status:** Aligned 2026-12-18 (P3-UX01) with
> [ADR-043 WebUI Product Principles](../adr/043-webui-product-principles.md),
> [ADR-047 WebUI Design System Direction](../adr/047-webui-design-system-direction.md),
> [ADR-048 Revised WebUI Navigation Model](../adr/048-webui-navigation-revised.md),
> [`left-panel-redesign-spec.md`](../left-panel-redesign-spec.md), and the
> shipped shell/glossary in
> [`ui/src/lib/shell/app-shell.ts`](../../../ui/src/lib/shell/app-shell.ts) and
> [`ui/src/lib/shell/operator-vocabulary.ts`](../../../ui/src/lib/shell/operator-vocabulary.ts).

## Top-level navigation

The route-level page definitions (and breadcrumb/header metadata) are:

1. Overview (`/`)
2. Clouds (`/clusters`; API/URL identifier remains `clusters`)
3. Hosts (`/nodes`; API/URL identifier remains `nodes`)
4. Instances (`/vms`; API/URL identifier remains `vms`)
5. Volumes (`/volumes`)
6. Networks (`/networks`)
7. Images (`/images`; redirect alias `/templates`)
8. Tasks (`/tasks`; SvelteKit 307 redirect from `/operations`; `/operations/{id}` redirects to `/tasks/{id}`)
9. Events (`/events`)
10. Alerts (`/alerts`)
11. Maintenance (`/maintenance`; direct URL/search only)
12. Settings (`/settings`; `/quotas` remains a quota-usage page under Settings, linked from Settings Administration)

The left panel adds the Design group above Overview (`Architecture Designer`
`/architectures/new`, `Architectures` `/architectures`) and lists Overview,
Resources (Default Cloud → Hosts → host → Instances, plus an Instances link),
and the global links Images, Networks, Volumes, Tasks, Events, Alerts, and
Settings. Maintenance and Backups (`/backup-jobs`) are not current global
left-panel links. `/maintenance` is reachable only by direct URL or search with
no in-app workflow link; `/backup-jobs` is a 501 capability-fence page stating
that backup and restore are not available in this release, not a reachable
backup workflow. `/observability` and `/overview` redirect to Overview (`/`).

## Operator vocabulary and compatibility

The UI deliberately uses familiar operator labels while existing API and route
identifiers stay stable for compatibility:

| Concept | UI label | Existing API/URL identifiers | Accepted search synonyms |
|---------|----------|------------------------------|--------------------------|
| Cloud | Cloud / Clouds | `cluster`, `clusters`, `fabric` | cluster, clusters, datacenter, dc, fabric |
| Host | Host / Hosts | `node`, `nodes` | node, nodes, server, machine, hypervisor |
| Instance | Instance / Instances | `vm`, `vms`, `workload` | vm, vms, virtual machine, workload, workspace, guest |
| Volume | Volume / Volumes | `volume`, `volumes`, `storage` | volume, volumes, disk, block device, storage |
| Network | Network / Networks | `network`, `networks`, `fabric` | network, networks, subnet, segment, fabric, vlan, vxlan |
| Image | Image / Images | `image`, `images`, `template`, `templates` | image, images, template, templates, iso, artifact |
| Task | Task / Tasks | `task`, `tasks`, `operation`, `operations`, `mutation` | task, tasks, operation, operations, job, action |
| Event | Event / Events | `event`, `events`, `audit` | event, events, audit, log, record |
| Alert | Alert / Alerts | `alert`, `alerts`, `incident` | alert, alerts, warning, incident, notification |

Compatibility paths avoid exposing old concepts, but redirects and metadata
aliases have different shipped behavior:

- `/storage` issues a 307 redirect to `/volumes`. The phantom storage-pool
  catalog was removed (#514); a Volume is a persistent block volume attached to
  an instance by volume ID, not a storage pool. Storage-class/backend-class
  concepts remain secondary/expert detail where they exist in the backend model.
- `/templates` issues a 307 redirect to `/images`.
- `/observability` and `/overview` issue 307 redirects to `/`.
- `/operations` issues a SvelteKit 307 redirect to `/tasks`, and
  `/operations/{id}` issues a 307 redirect to `/tasks/{id}`. The older
  "Operation Pipeline"/operation-detail paths stay bookmark-compatible while
  operator-facing links use the canonical Tasks and task-detail routes.
  `getPageDefinition` also retains the `/operations` metadata alias for
  active-state compatibility.
- `/quotas` renders the quota-usage page under Settings
  (`ui/src/routes/quotas/+page.svelte`), linked from the Settings
  Administration area and command search; it is not a redirect to `/settings`,
  though app-shell metadata treats `/quotas` as a Settings alias.

Navigation, breadcrumbs, page headers, forms, actions, and empty states use
this vocabulary and the reusable copy in
`ui/src/lib/shell/operator-vocabulary.ts` and shared shell components. Expert
terms (KVM, VXLAN, NBD, Landlock, qcow2, backend class, placement policy,
inheritance, stable resource IDs) remain accessible in operational/expert
detail when technically useful.

## Global search and command palette

The shell exposes one command palette owned by the root layout and
`ui/src/lib/stores/commandPalette.svelte.ts`. The top command bar button,
`Ctrl+K`/`Meta+K` (both modifiers are accepted on every platform), and the
keyboard shortcut help entry all open that same palette. Escape and choosing a
result close it and restore focus to the invoking control.

Palette results are grouped into actions, pages, and authorized resources.
Search accepts the operator synonyms in the table above (`VM`/`vms` →
Instances, `node`/`nodes` → Hosts). Resource results show the resource type,
name, stable ID, and host placement context when available (for an instance,
the host name and ID). Selecting an action only navigates or opens a form; it
never submits a mutation.

Search coverage is truthful:

- The root layout indexes only pages, actions, and the authorized Hosts and
  Instances already loaded by the shell's existing inventory client. Search
  does not issue additional fetches for other resource kinds.
- The palette explicitly states when only loaded inventory is indexed, when
  inventory is loading or unavailable, and when a refresh failed while last
  loaded inventory is still shown.
- The palette always links to the full `/nodes` (Hosts) and `/vms` (Instances)
  inventory pages for resources outside the loaded set.

Recent palette results are capped at 10, persist only the minimal identity
fields needed to re-hydrate a result (`id`, `type`, `name`; no credentials,
routes, IP/host metadata, keywords, or customer inventory details), and are
cleared on logout, session expiry, account sign-in, and password-change
sign-out. Stored routes are re-derived from canonical pages/actions or loaded
inventory instead of trusting persisted links.

### Route/query form intents

Create/import commands and quick actions share a documented route/query
contract in `ui/src/lib/shell/route-intent.ts`:

| Command | URL | Destination form |
|---------|-----|------------------|
| Create instance | `/vms?create=1` | `CreateVMModal` on the Instances page |
| Create network | `/networks?create=1` | `CreateNetworkModal` on the Networks page |
| Create volume | `/volumes?create=1` | `CreateVolumeModal` on the Volumes page (existing operator/admin gate preserved) |
| Import image | `/images?import=1` | `ImportImageModal` on the Images page |

When the operator is already on the destination list page, choosing a command
preserves its existing query/filter parameters while adding the intent
parameter. Each destination page consumes the intent on navigation, opens its
existing form, and removes only that query parameter with a shallow replace so
filters and normal list visits (`/vms`, `/networks`, `/volumes`, `/images`)
behave unchanged. Opening a form never submits it or changes server state.

### Tasks vs Events

- **Tasks** are mutation operations. They change desired state and record who
  requested the change (Requested by), resource scope, duration, status, and
  failure details.
- **Events** are immutable audit records of what happened or was observed.
- Copy must not use "task" and "event"/"audit" interchangeably. Alerts and
  acknowledgement live under Alerts, not Events.

### Volumes vs storage pools/backends

- **Volumes** is the inventory of block volumes: attached instance, size,
  backend class/storage class, health, and the last task that changed it.
- Storage pools/backends/storage classes are distinct concepts and must not be
  presented as a "Storage Pools" catalog in the left panel or page header.
- The `/storage` route redirects to `/volumes` so old links do not 404.

### Progressive depth

1. **Overview** — reported cloud, host, and instance health; observed versus
   desired instance state; active tasks; alerts needing attention. Overview
   renders only data-backed fields returned by the control plane; aggregate
   CPU/memory/storage utilisation is not emitted by the BFF and is not shown.
   Status shown here is data-backed or marked unknown, never an ornamental
   badge.
2. **Operational detail** — resource state, placement, allocation vs usage vs
   capacity with units, public exposure, retention, downtime, and safe mutation
   actions.
3. **Expert detail** — stable IDs, backend/storage class, placement policy and
   inheritance, hypervisor overrides, diagnostics, and raw technical fields.
   Expert detail is linked from the operational view, not a replacement for it.

Decision-critical consequences (downtime, public exposure, data retention, data
loss, irreversible deletion) must never be hidden behind progressive
disclosure. Desired state and observed state stay distinct (#799): a control
plane projection is never presented as an observation. Explicit
`observed_power_state` wins after authority `Failed`/`Pending`; without one,
legacy health-qualified state applies, and otherwise power state remains
`unknown`. Header/detail/list/sidebar/console/actions share that qualified
status, and Start/Run is disabled when the VM is observed Running.

## Overview page
Shows data-backed fields reported by the overview endpoint:
- summary of reported fleet state (host reporting, instance state, active tasks)
- host reporting and degraded-host counts
- observed versus desired instance state, kept distinct (#799)
- active tasks, recent tasks, and active-task counts
- alerts needing attention and unresolved alert counts

The overview does not show aggregate CPU, memory, or storage usage because the
control-plane overview response does not report those fields; no dead usage
cards or Resource usage pressure panel are rendered.

## Clouds page
Shows cloud/cluster inventory and datacenter scope (`/clusters` route). Copy uses
"Clouds"; API identifiers remain `clusters`.

## Hosts page
List columns:
- host name
- cloud
- status (observed host state)
- CPU capacity
- Memory capacity
- Storage capacity
- hypervisor capability
- version

List filters include state/readiness and a separate Maintenance filter; the
status cell shows only the observed host state, not a merged maintenance state.

Host detail:
- Header summary: host name, `Host ID`, lifecycle state, and lifecycle actions
- Capacity cards: CPU capacity, Memory capacity, Storage capacity, Network
- Host summary: Lifecycle state, Health, Storage capacity, Network, KVM
- Host metrics: contextual monitoring panel for this host
- Instances on this host: table of instances placed on this host
- Recent tasks
- Support rail: Health; Host details (Version, Uptime, Last check-in);
  Configuration (Host ID, Version, CPU capacity, Memory capacity, Storage
  backend, Hypervisor Capabilities)

Host detail does not render host-scoped Volumes/Networks filtered links, an
Events section, or a separate expert diagnostics section; stable host
configuration fields live in the Configuration card and the global Volumes and
Networks pages remain reachable from global navigation.

## Instances page
List columns:
- instance name
- host
- power state (observed vs desired/source explicitly qualified)
- health
- vCPUs (allocated configuration, not usage)
- allocated memory
- volume count
- network count
- tags
- last task

Instance detail:
- Summary (power state, health, vCPUs, allocated memory, volumes, networks)
- Console (serial-only over WebSocket; graphical VGA/VNC/display is unsupported
  by pinned Cloud Hypervisor v53 and explicitly out of scope. An explicitly
  labeled **Restart instance** control uses the audited `RebootVm`/`restart`
  mutation with confirmation and observed power-state/role gating; it is not
  Ctrl-Alt-Del and never synthesizes Ctrl-Alt-Del over serial)
- Boot log
- Events
- Metrics (CPU usage, memory usage where reported)
- Snapshots
- Expert detail (stable instance/volume IDs, placement policy, hypervisor
  overrides and inheritance, diagnostics)

Only tabs the page actually renders are declared. Configuration/volume/network
relationships stay reachable from Summary and the support rail.

## Volumes page
List columns:
- volume name
- backend class / storage class (secondary detail)
- attached instance
- health
- size (explicit unit, e.g. GiB/GB as reported by API)
- policy where applicable
- host
- last task

The page explains that a volume is not a storage pool; route metadata documents
the `/storage` redirect to `/volumes`.

## Networks page
List columns:
- network name
- scope
- health
- attached instances
- public exposure
- last task

Low-level data-plane details (for example VXLAN/VLAN identifiers) stay in
expert detail while public exposure remains visible at the operational level.

## Images page
Manages reusable OS images, templates, and cloud-init scripts. Copy may mention
qcow2/OS/architecture as technical attributes; templates are not called
"artifacts" in primary labels.

## Tasks page
Filters:
- resource type
- status
- time window
- operation type
- host
- actor / Requested by

Columns include Requested by, resource scope, duration, status, and failure
code/message.

## Events / Alerts pages
Events filters:
- severity
- resource
- type/state

Events are audit records; Alerts own rule-driven notifications, incident
lifecycle, acknowledgment/silence, and delivery records.

## Maintenance page
Reachable by direct URL or command search only; no in-app workflow links to it
in this release. Coordinates node-scoped maintenance windows and explicit host
actions. Maintenance windows are operator coordination records: creating,
cancelling, or clock-derived starting/ending a window does not enter
maintenance, pause scheduling, drain, stop, or move instances. Operators and
admins can create a window for a live host with a reason and UTC start/end
times and cancel non-terminal windows; terminal/cancelled windows stay visible
with truthful scope, affected-host known/unknown state, requester/updater, and
timestamps. Only node-scoped windows are available: cluster/datacenter-scoped
windows remain blocked on an authoritative cluster-membership contract and are
not claimed by the API or UI. Labels use Hosts and Instances; host actions
reuse familiar verbs (Enter maintenance, Exit maintenance, Drain host, Pause
scheduling, Resume scheduling, and admin-only Remove host). Enter maintenance
forces only with a reason, never stops or migrates instances, and is refused
while persisted re-home/drain status blocks entry (unresolved plan, in-flight
or needs-attention entries, or non-terminal migrations). Drain host is the
explicit operator trigger for a bounded control-plane re-home plan where node
authority supports it; only persisted plan/entry status is shown per host on
demand (read-only, with loading/error/truncation truth and no optimistic
progress), and maintenance windows, scheduling pause, health failure, or
unreachable hosts never start a plan. Re-home plan cancel/resume/retry controls
are not exposed in this surface. Drain host defaults to
`allow_workload_stop=false`: on core-managed hosts, preflight-clean migratable
instances follow the re-home path, while preflight-refused or Blocked instances
stay running and block drain. With the explicit stop opt-in, core-managed hosts
still re-home preflight-clean migratable instances and explicitly stop only
preflight-refused or Blocked entries rather than converting them into
migrations, while failed/rolled-back/cancelled migration outcomes are neither
migrated nor silently stopped; legacy hosts stop affected instances. Exit
maintenance requires fresh host evidence. Actions never hide the resulting
tasks, events, or alerts, and no automatic evacuation, HA failover,
self-healing, or cluster-wide re-home scheduling control is claimed in this
release.

## Settings page
Covers environment information, users and access (roles, display names, last
sign-in), hypervisor settings (expert detail with friendly labels and technical
descriptions), and resource quotas (Instances, vCPUs, Memory, Storage,
Networks). Quota copies state allocation/quota usage explicitly. The Settings
Administration area links to `/quotas`, and command search indexes the Quotas
page.

## Architecture Designer
The Design group exposes Architecture Designer and Architectures. Copy uses
hosts, networks, storage backends (datastores), and instances, distinguishes
desired topology from current inventory/observed state, and avoids stale phase
wording. Validation, fleet check, plan, drift, and run views keep stable test
IDs and use "current inventory" rather than invented live telemetry claims.
