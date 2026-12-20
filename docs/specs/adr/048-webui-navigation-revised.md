# ADR-048 — Revised WebUI Navigation Model (Cloud/Hosts/Instances)

## Status
Accepted — revised 2026-12-18 (P3-UX01 operator vocabulary and truthful shipped hierarchy)

## Date
2026-06-13

## Context
[ADR-045](045-webui-navigation-model.md) (2026-04-15) defined the original
left-panel navigation hierarchy using platform-engineer terminology: "Datacenters /
Clusters", "Nodes", and "Virtual Machines". As implementation progressed, that
taxonomy proved poorly aligned with the operator-facing language used by adjacent
private-cloud and public-cloud products:

- "Node" is overloaded (Kubernetes node, cluster node, hardware node) and reads
  as platform-internal jargon to many operators.
- "Virtual Machines" is verbose; the surrounding ecosystem (AWS EC2, GCE,
  Proxmox community usage, OpenStack Nova) uses **Instances** as the operator-
  facing noun for a running compute unit.
- "Datacenter / Cluster" forced an artificial distinction at MVP scale; a
  single sovereign cloud rooted at "Default Cloud" matches the actual deployment
  topology and leaves room for multi-cloud later.

The implemented design captured in [`left-panel-redesign-spec.md`](../left-panel-redesign-spec.md)
adopted the revised taxonomy. The shipped UI in
[`ui/src/lib/components/shell/SidebarNav.svelte`](../../../ui/src/lib/components/shell/SidebarNav.svelte),
[`NavInfrastructureTree.svelte`](../../../ui/src/lib/components/shell/NavInfrastructureTree.svelte),
and [`NavGlobalLinks.svelte`](../../../ui/src/lib/components/shell/NavGlobalLinks.svelte)
uses Cloud / Hosts / Instances. ADR-045 was never marked superseded, leaving the
ADR record contradicting both the spec and the code.

The original revision also kept a "Storage Pools" global label after the phantom
storage-pool catalog was removed (#514). That label described a catalog that no
longer exists and contradicted the actual block-storage model. It also presented
host-scoped Networks/Storage/Images links that never shipped in the left panel,
and listed "Fleet Overview" / ornamental page badges that are not part of the
operational UI. Host-scoped filtered list views are not implemented either:
`/vms`, `/networks`, and `/volumes` remain global lists. This revision makes the
ADR match what ships.

## Decision
The primary navigation and operator vocabulary are:

```
DESIGN
  Architecture Designer   /architectures/new
  Architectures           /architectures

OVERVIEW
  Overview                /

RESOURCES
  Default Cloud
    Hosts
      <host-name>
        Instances
  Instances               /vms

GLOBAL
  Images                  /images
  Networks                /networks
  Volumes                 /volumes
  Tasks                   /tasks
  Events                  /events
  Alerts                  /alerts
  Settings                /settings
```

Route identifiers are intentionally decoupled from labels and stay unchanged for
API and bookmark compatibility: `/clusters`, `/nodes`, `/vms`, `/volumes`,
`/networks`, `/images`, `/tasks`, `/events`, `/alerts`, `/backup-jobs`,
`/maintenance`, `/settings`, `/architectures`. Compatibility paths are handled in two distinct ways — HTTP redirects and
app-shell metadata aliases are not interchangeable:

| Compatibility path | Shipped behavior | Canonical section | Reason |
|--------------------|------------------|-------------------|--------|
| `/storage` | SvelteKit 307 redirect to `/volumes` (`ui/src/routes/storage/+page.ts`) | Volumes | Phantom storage-pool catalog removed (#514) |
| `/templates` | SvelteKit 307 redirect to `/images` (`ui/src/routes/templates/+page.ts`) | Images | Images and templates share the image library |
| `/observability` | SvelteKit 307 redirect to `/` (`ui/src/routes/observability/+page.ts`) | Overview | Former fabricated telemetry page removed; monitoring is contextual on host/instance detail |
| `/overview` | SvelteKit 307 redirect to `/` (`ui/src/routes/overview/+page.ts`) | Overview | Legacy overview path |
| `/operations` | SvelteKit 307 redirect to `/tasks` (`ui/src/routes/operations/+page.ts`); `getPageDefinition` also retains the metadata alias for active-state compatibility | Tasks | Older "Operation Pipeline" label retired; legacy bookmarks and links resolve to the canonical Tasks page |
| `/operations/{id}` | SvelteKit 307 redirect to `/tasks/{id}` (`ui/src/routes/operations/[id]/+page.ts`) | Tasks / Task detail | Legacy operation-detail links and bookmarks resolve to the canonical deep-linkable task detail route |
| `/quotas` | Renders its own quota-usage page (`ui/src/routes/quotas/+page.svelte`) linked from the Settings Administration area and command search; the app-shell metadata alias maps it to the Settings definition | Settings / Quotas | Resource quotas are part of Settings; this is not a redirect to `/settings` |

The global left panel intentionally lists the seven sections above. Maintenance
(`/maintenance`) and Backups (`/backup-jobs`) are not current global left-panel
links. `/maintenance` is reachable only by direct URL or command search; there
is no in-app workflow link to it. `/backup-jobs` renders a 501 capability-fence
page stating "Backup and restore are not available in this release" and is not
a reachable backup workflow. `/quotas` is reachable from the Settings
Administration link and command search.

### Operator Vocabulary (shipped source of truth)

The reusable glossary lives in
[`ui/src/lib/shell/operator-vocabulary.ts`](../../../ui/src/lib/shell/operator-vocabulary.ts)
and is consumed by shell metadata, search, and shared copy.

| Concept | Operator label | Existing API/URL identifiers | Search synonyms |
|---------|----------------|------------------------------|-----------------|
| Cloud | Cloud / Clouds | `cluster`, `clusters`, `fabric` | cluster, clusters, datacenter, dc, fabric |
| Host | Host / Hosts | `node`, `nodes` | node, nodes, server, machine, hypervisor |
| Instance | Instance / Instances | `vm`, `vms`, `workload` | vm, vms, virtual machine, workload, workspace, guest |
| Volume | Volume / Volumes | `volume`, `volumes`, `storage` | volume, volumes, disk, block device, storage |
| Network | Network / Networks | `network`, `networks`, `fabric` | network, networks, subnet, segment, fabric, vlan, vxlan |
| Image | Image / Images | `image`, `images`, `template`, `templates` | image, images, template, templates, iso, artifact |
| Task | Task / Tasks | `task`, `tasks`, `operation`, `operations`, `mutation` | task, tasks, operation, operations, job, action |
| Event | Event / Events | `event`, `events`, `audit` | event, events, audit, log, record |
| Alert | Alert / Alerts | `alert`, `alerts`, `incident` | alert, alerts, warning, incident, notification |

Copy rules that follow from the glossary:

- **Volumes are not a storage-pool catalog.** A Volume is a persistent block
  volume attached to an instance by volume ID. Existing storage-class/backend
  concepts stay in secondary labels and expert detail ("Backend class",
  "storage class selects the backend class"); the phantom pool catalog is gone.
- **Tasks are mutation operations; Events are audit records.** Tasks describe
  changes to desired state, who requested them, duration, and failure details.
  Events describe what happened or was observed and are immutable audit records.
  Neither label may be used as a synonym for the other.
- **Familiar labels win over platform jargon.** Use Hosts not nodes, Instances
  not VMs/workloads, Clouds not clusters/fabrics, Images not artifacts. Expert
  terms (KVM, VXLAN, Landlock, backend class, placement policy, qcow2) remain
  accessible in secondary labels, descriptions, and expert detail where they add
  precision.
- **Search accepts legacy synonyms while routes stay stable.** Searching `VM`
  or `workload` finds Instances; `node` or `server` finds Hosts; `cluster` finds
  Clouds; `storage` or `disk` finds Volumes.
- **One command palette, truthful coverage.** The top command bar, `Ctrl+K`
  and `Meta+K` open a single root-layout palette grouping actions, pages, and
  authorized loaded resources. The palette states that only loaded authorized
  inventory is indexed and links to the full Hosts/Instances lists instead of
  fetching unauthorized resources. Create/import commands open real forms via
  route/query intents (`?create=1` / `?import=1`), consumed once by the target
  page without performing a mutation; see the WebUI information architecture
  spec for the contract.

### Rename Rules
- **Datacenter / Cluster / Default-DC** → **Cloud** (Infrastructure root)
- **Nodes** → **Hosts** (topology tree)
- **Virtual Machines / VMs / workloads** → **Instances** (topology tree + global)
- **Storage Pools** → **Volumes** (global) — the pool catalog was removed, not renamed
- **Fleet Overview / Saved Topologies** → **Overview / Architectures**
- Other global items keep their plain operator-facing labels (Images, Networks,
  Tasks, Events, Alerts, Settings).

The detail-page tab pattern from ADR-045 (Summary, Configuration, Tasks,
Events, Related Resources) is **retained where the shipped detail page exposes
those tabs**; only the top-level taxonomy and labels are revised. Pages must not
declare tabs or actions that are not implemented.

### Progressive Depth
Operator-facing pages follow the progressive-depth model from ADR-043 and
ADR-047:

1. **Overview** — plain-language health, reported host/instance state, active
   tasks, and alerts needing attention. Overview renders only fields returned by
   the control plane; aggregate CPU/memory/storage utilisation is not reported,
   so no usage cards or pressure panel are shown. No ornamental status badges;
   every status shown is backed by data or explicitly marked unknown.
2. **Operational detail** — resource-specific state, placement, capacity,
   allocation vs usage, public exposure, retention/downtime consequences, and
   safe mutations with explicit labels and units.
3. **Expert detail** — stable IDs, backend/storage class, placement policy and
   inheritance, hypervisor overrides, diagnostics, and raw technical fields.
   Expert detail is reachable from the operational view and never replaces it.

Downtime, public exposure, data retention, irreversibility, and other
decision-critical consequences must never be hidden behind progressive
disclosure.

### Status and Badges
The page header carries data-backed eyebrow/title/description/actions only.
Static "Operational", "Task-linked", "Policy-aware", or similar ornamental
badges were removed from page definitions; status is rendered from actual
resource/task data or marked unknown.

### Capability Presentation
Supported actions use familiar verbs. Unsupported actions remain clearly
unavailable with a reason (for example, "Rename is not yet supported" or
"Not available in this release") and never silently succeed or fake progress.

This ADR **supersedes [ADR-045](045-webui-navigation-model.md)**.

## Consequences
Pros:
- Operator-facing, cloud-native vocabulary consistent with AWS/GCE/Proxmox usage.
- ADR record matches the implementing spec, design system, and shipped code.
- Removes "Node/VM" platform-engineer-isms that do not survive contact with operators.
- Removes the phantom storage-pool catalog label and ornamental page badges.
- Clearer single-cloud rooting (Default Cloud) without prematurely modeling
  multi-datacenter taxonomy.
- Stable route identifiers preserve API/bookmark compatibility while labels
  become familiar.

Cons:
- "Host" overlaps slightly with "host machine" terminology in some docs; needs
  consistent usage in user-facing copy.
- Backend route paths still use legacy `/nodes/{id}` and `/vms/{id}`; UI labels
  and routes are intentionally decoupled until a separate ADR addresses route
  rename cost vs. churn.
- Compatibility redirects and metadata aliases must stay truthful as routes
  evolve; `/operations` and `/operations/{id}` are SvelteKit 307 redirects to
  the canonical task routes, and `/quotas` remains a quota page linked from
  Settings Administration rather than a redirect.

## Related ADRs
- Supersedes: [ADR-045 WebUI Navigation Model](045-webui-navigation-model.md)
- Product principles: [ADR-043 WebUI Product Principles](043-webui-product-principles.md)
- Task and state model: [ADR-046 WebUI Task and State Model](046-webui-task-and-state-model.md)
- Design direction: [ADR-047 WebUI Design System Direction](047-webui-design-system-direction.md)
- Implementing specs: [`docs/specs/left-panel-redesign-spec.md`](../left-panel-redesign-spec.md),
  [`docs/specs/spec/webui-information-architecture.md`](../spec/webui-information-architecture.md),
  [`docs/specs/spec/webui-design-system-spec.md`](../spec/webui-design-system-spec.md)
- Implementation: [`ui/src/lib/components/shell/SidebarNav.svelte`](../../../ui/src/lib/components/shell/SidebarNav.svelte),
  [`ui/src/lib/shell/app-shell.ts`](../../../ui/src/lib/shell/app-shell.ts),
  [`ui/src/lib/shell/operator-vocabulary.ts`](../../../ui/src/lib/shell/operator-vocabulary.ts)

## Follow-up
- Resolved 2026-12-18 (P3-UX01): [`docs/specs/spec/webui-information-architecture.md`](../spec/webui-information-architecture.md)
  was realigned with this ADR, the implemented left panel, and the operator
  glossary.
