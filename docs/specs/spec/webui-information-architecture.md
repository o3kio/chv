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
8. Tasks (`/tasks`; app-shell metadata alias `/operations`, no standalone route)
9. Events (`/events`)
10. Alerts (`/alerts`)
11. Maintenance (`/maintenance`)
12. Settings (`/settings`; `/quotas` remains a quota-usage page under Settings)

The left panel adds the Design group above Overview (`Architecture Designer`
`/architectures/new`, `Architectures` `/architectures`) and lists Overview,
Resources (Default Cloud → Hosts → host → Instances, plus an Instances link),
and the global links Images, Networks, Volumes, Tasks, Events, Alerts, and
Settings. Maintenance and Backups (`/backup-jobs`) remain available routes but
are not current global left-panel links. `/observability` and `/overview`
redirect to Overview (`/`).

## Operator vocabulary and compatibility

The UI deliberately uses familiar operator labels while existing API and route
identifiers stay stable for compatibility:

| Concept | UI label | Existing API/URL identifiers | Accepted search synonyms |
|---------|----------|------------------------------|--------------------------|
| Cloud | Cloud / Clouds | `cluster`, `clusters`, `fabric` | cluster, datacenter, fabric |
| Host | Host / Hosts | `node`, `nodes` | node, server, machine |
| Instance | Instance / Instances | `vm`, `vms`, `workload` | vm, virtual machine, workload, guest |
| Volume | Volume / Volumes | `volume`, `volumes`, `storage` | volume, disk, block device, storage |
| Network | Network / Networks | `network`, `networks` | network, subnet, segment, vlan, vxlan |
| Image | Image / Images | `image`, `images`, `template`, `templates` | image, template, iso |
| Task | Task / Tasks | `task`, `tasks`, `operation` | task, operation, job, action |
| Event | Event / Events | `event`, `events`, `audit` | event, audit, log, record |
| Alert | Alert / Alerts | `alert`, `alerts` | alert, warning, incident, notification |

Compatibility paths avoid exposing old concepts, but redirects and metadata
aliases have different shipped behavior:

- `/storage` issues a 307 redirect to `/volumes`. The phantom storage-pool
  catalog was removed (#514); a Volume is a persistent block volume attached to
  an instance by volume ID, not a storage pool. Storage-class/backend-class
  concepts remain secondary/expert detail where they exist in the backend model.
- `/templates` issues a 307 redirect to `/images`.
- `/observability` and `/overview` issue 307 redirects to `/`.
- `/operations` is an app-shell metadata alias for Tasks in
  `getPageDefinition`; there is no standalone `/operations` route directory.
- `/quotas` renders the quota-usage page under Settings
  (`ui/src/routes/quotas/+page.svelte`); it is not a redirect to `/settings`,
  though app-shell metadata treats `/quotas` as a Settings alias.

Navigation, breadcrumbs, page headers, forms, actions, and empty states use
this vocabulary and the reusable copy in
`ui/src/lib/shell/operator-vocabulary.ts` and shared shell components. Expert
terms (KVM, VXLAN, NBD, Landlock, qcow2, backend class, placement policy,
inheritance, stable resource IDs) remain accessible in operational/expert
detail when technically useful.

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

1. **Overview** — cloud, host, and instance health; capacity usage; active
   tasks; alerts needing attention. Status shown here is data-backed or marked
   unknown, never an ornamental badge.
2. **Operational detail** — resource state, placement, allocation vs usage vs
   capacity with units, public exposure, retention, downtime, and safe mutation
   actions.
3. **Expert detail** — stable IDs, backend/storage class, placement policy and
   inheritance, hypervisor overrides, diagnostics, and raw technical fields.
   Expert detail is linked from the operational view, not a replacement for it.

Decision-critical consequences (downtime, public exposure, data retention, data
loss, irreversible deletion) must never be hidden behind progressive
disclosure. Desired state and observed state stay distinct (#799): a control
plane projection is never presented as an observation, and unobserved power
state remains `unknown`.

## Overview page
Shows:
- summary of cloud, host, and instance health
- host reporting and readiness
- observed instance state
- resource usage (CPU, memory, storage) with explicit scope
- active tasks
- alerts needing attention and recent failures
- maintenance windows in effect

## Clouds page
Shows cloud/cluster inventory and datacenter scope (`/clusters` route). Copy uses
"Clouds"; API identifiers remain `clusters`.

## Hosts page
List columns:
- host name
- cloud
- state / readiness
- CPU usage (with host capacity context)
- memory usage
- storage summary
- network health
- version
- maintenance state

Host detail:
- Summary / operational detail (placement, capacity, maintenance state)
- Instances on this host
- Volumes and Networks filtered links (`?node_id={id}`) where available
- Tasks
- Events
- Expert detail (stable host ID, agent/version diagnostics, backend details)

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
- Console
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
Coordinates maintenance windows and host draining. Labels use Hosts and
Instances; actions use familiar verbs (Enter maintenance, Drain host, Pause
scheduling, Resume scheduling, Remove host) and never hide the resulting tasks,
events, or alerts.

## Settings page
Covers environment information, users and access (roles, display names, last
sign-in), hypervisor settings (expert detail with friendly labels and technical
descriptions), and resource quotas (Instances, vCPUs, Memory, Storage,
Networks). Quota copies state allocation/quota usage explicitly and links to
`/quotas`.

## Architecture Designer
The Design group exposes Architecture Designer and Architectures. Copy uses
hosts, networks, storage backends (datastores), and instances, distinguishes
desired topology from current inventory/observed state, and avoids stale phase
wording. Validation, fleet check, plan, drift, and run views keep stable test
IDs and use "current inventory" rather than invented live telemetry claims.
