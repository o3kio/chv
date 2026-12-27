# ADR-055 — VM Performance Profiles, CPU Topology, and Core Scheduling

## Status

**Proposed — 2026-12-26.** Decision record for
[issue #1256](https://github.com/o3kio/chv/issues/1256) (Wave 4 lane L2).

**Slice 1 is implemented; slices 2–4 remain follow-ups and #1256 stays
open.** Slice 1 adds only the explicit Cloud Hypervisor v53 knobs
`cpus.topology` (threads/cores/dies/packages) and `cpus.core_scheduling`
(`Vm`/`Vcpu`/`Off`) as additive optional VM compute fields. It defines the
named profiles below and resolves profile input at the domain/API boundary,
but only `standard` maps to a supported slice-1 configuration. `dedicated`
and `numa-aligned` are refused with a typed unsupported error instead of being
mapped to weaker knobs.

This ADR does **not** claim any of the following:

- no host vCPU pinning, dedicated-CPU allocation, scheduler exclusivity,
  SMT-sibling isolation, or host scheduler capability;
- no `cpus.affinity` emission or placement;
- no hugepage-size selection, hugepage pool reservation, or free-page
  capacity accounting;
- no guest NUMA topology, host NUMA memory binding, or `memory.zones`;
- no migration re-pin, cross-host placement equivalence check, or profile
  migration in slice 1; and
- no nested-KVM or host-thread qualification evidence. See
  [`docs/evidence/performance-profile-slice1-1256.md`](../../evidence/performance-profile-slice1-1256.md).

Relationship to existing decisions:

- **Uses** [ADR-016](016-evolve-chv-agent-into-cellhv-core.md): CellHV Core
  remains the sole desired-state, journal, and lifecycle authority.
- **Uses** [ADR-017](017-core-compatibility-invariants.md): Cloud Hypervisor
  v53.0 is the Core 1.0 VMM and support claims must be evidence-backed.
- **Uses** [ADR-014](014-api-evolution.md): fields are additive and absent
  fields preserve prior behavior and bytes.
- **Uses** [ADR-050](050-retire-legacy-authority.md): new capability is
  core-managed/core-native work and never a direct browser-to-VMM path.
- **Interacts with** [ADR-052](052-live-vm-cpu-memory-hotplug-reservations.md):
  create-time CPU reservations and stopped/next-boot compute updates remain
  authoritative; this ADR does not enable live CPU/memory hotplug.
- **Does not amend or supersede any ADR.** No capacity-accounting,
  host-placement, or migration protocol contract is changed in slice 1.

## Context

### Current truthful state

Before slice 1, `ComputeSpec` carried only `vcpus` and `memory_bytes`, and the
Cloud Hypervisor create payload emitted `cpus.boot_vcpus`/`cpus.max_vcpus`
plus only the legacy nested-CPU synthetic topology when `hypervisor_overrides`
requested nested virtualization. There was no durable explicit
`cpus.topology`, no `cpus.core_scheduling`, and no named performance profile.

Cloud Hypervisor v53 accepts `cpus.topology` with four required `u16`
dimensions (`threads_per_core`, `cores_per_die`, `dies_per_package`,
`packages`) and `cpus.core_scheduling` as `Vm`, `Vcpu`, or `Off`. Its
configuration validator requires non-zero dimensions, x86_64
`threads_per_core <= 2`, aarch64 `dies_per_package == 1`, and
`threads * cores * dies * packages == max_vcpus`. The restore normalizer
already enforced the same bounds and product rule for snapshots.

Those knobs describe guest-visible topology and host core-scheduling grouping.
They do **not** by themselves allocate or pin host CPUs, make guest topology
truthful about host SMT sibling placement, reserve hugepages, or bind memory to
host NUMA nodes.

The control plane's durable desired-state row and migration destination
definition have no typed carrier for these new compute fields, and slice 1
intentionally adds **no database migration**. Therefore, while the Core
definition and node-local persisted runtime config can carry the explicit
fields, a migration path that rebuilds a definition from control-plane columns
would drop them. Slice 1 must fail closed rather than silently migrate a VM
without its placement.

### Why named profiles must not overclaim

A named profile is a product-level intent, not a raw Cloud Hypervisor
configuration passthrough. Mapping `dedicated` or `numa-aligned` onto only
`topology` + `core_scheduling` in slice 1 would let an operator believe the VM
has exclusive host CPUs, SMT isolation, or NUMA-local hugepages when none of
those are implemented. That is a false capability claim. The domain boundary
therefore resolves profiles into explicit supported fields only when the
profile's full semantics are implemented, and refuses the rest.

## Decision

### 1. Named performance profiles

Define three named profiles at the domain/API boundary:

| Profile | Intended full semantics | Slice 1 behavior |
|---------|-------------------------|------------------|
| `standard` | Today's behavior: no explicit topology, no explicit core scheduling, no host placement or memory policy. | Supported. Resolves to both slice-1 knobs absent; durable definition does not store the profile name. |
| `dedicated` | Exclusive durable host vCPU allocation/pinning for all vCPUs, a matching explicit guest topology, `core_scheduling = Vm`, and SMT-sibling isolation rules (slices 2–3). | **Refused** with typed unsupported error naming the missing pinning/scheduler capabilities. No pinning or exclusivity is claimed. |
| `numa-aligned` | Guest NUMA topology (`numa[]`), host-NUMA-bound memory zones (`memory.zones[]`), aligned guest CPU/memory placement, and optional 1G hugepage capacity accounting (slices 2 and 4). | **Refused** with typed unsupported error naming the missing NUMA/hugepage capabilities. No NUMA or hugepage claim is made. |

Rules:

- A named profile and explicit `topology`/`core_scheduling` knobs are mutually
  exclusive on the same create/update request. Combining them is an
  `InvalidArgument` at field `profile`/`compute.profile`, refused before
  journaling or any VMM side effect.
- Profile resolution happens at the domain/API boundary (Core/legacy VM spec
  parsing and legacy cache import). The durable Core definition stores only
  the resolved explicit fields for slice-1 knobs. No `profile` field is stored
  in the Core definition, and no raw Cloud Hypervisor JSON/config blob is
  accepted or persisted.
- Unknown profile names are rejected by strict serde enumeration
  (`standard`, `dedicated`, `numa-aligned`; kebab-case). Unknown or
  lowercase/mixed-case `core_scheduling` values are rejected.
- Updates using a profile replace both resolved knobs together; `standard`
  therefore clears prior explicit slice-1 placement.

### 2. Slice 1 explicit knobs and validation

`cpus.topology` is modeled as a strict struct with all four `u16` fields
required (unknown fields rejected; partial objects rejected):

```text
threads_per_core, cores_per_die, dies_per_package, packages
```

Validation matches pinned Cloud Hypervisor v53 and the restore normalizer:

- all four dimensions must be non-zero;
- x86_64 requires `threads_per_core <= 2`;
- aarch64 requires `dies_per_package == 1`;
- `threads_per_core * cores_per_die * dies_per_package * packages == vcpus`;
- `vcpus` must be in `1..=MAX_SUPPORTED_VCPUS` (8192 on x86_64 Linux, 255
  elsewhere), shared across the model, payload builder, and restore
  normalizer.

`cpus.core_scheduling` is modeled as an enum with exact PascalCase wire
values `Vm`, `Vcpu`, and `Off`.

Validation is applied at the Core model boundary, legacy spec conversion,
legacy cache import, runtime `VmConfig` validation, and payload construction;
partial or invalid topology/core-scheduling values fail with structured
errors **before** journaling, persistence mutation, or any VMM HTTP call.
Explicit topology takes precedence over the legacy nested-CPU synthetic
topology when both would apply; `core_scheduling` is additive.

Absent fields must preserve historical payload bytes exactly: no
`cpus.topology` key unless explicitly configured or synthesized by the legacy
nested-CPU override, and no `cpus.core_scheduling` key unless configured.
When configured, the runtime emits only the exact Cloud Hypervisor v53 JSON
keys `cpus.topology` and/or `cpus.core_scheduling`; there is no raw VmConfig
passthrough.

### 3. Durable model, updates, persistence, restore, and migration

- **Core durable model.** `cellhv-core-types::ComputeSpec` gains optional
  `topology` and `core_scheduling` fields with `serde(default,
  skip_serializing_if = "Option::is_none")`. Existing definitions without
  these fields deserialize unchanged and re-serialize without new keys.
- **Legacy definition compatibility.** `chv-agent-core::spec::VmSpec` accepts
  optional `topology`, `core_scheduling`, and `profile` JSON input. Topology
  and core scheduling are tri-state on update: omitted preserves the current
  Core field, present object/value replaces it, and explicit JSON `null`
  clears it. Resize preserves placement and refuses a vCPU change that would
  make an explicit topology product inconsistent.
- **Runtime config.** `chv-hypervisor-api::VmConfig` carries optional
  `topology` and `core_scheduling`; Core runtime create and migration standby
  paths pass the definition's fields. Legacy direct create and reconciler
  paths resolve the legacy spec placement and pass the same fields.
- **Next-boot persistence.** Stopped/next-boot compute updates persist the
  replacement placement into `vm-config.json` with atomic write, readback,
  and placement-match verification. Explicit absence clears the keys; the
  placement-match check requires both keys absent (`null` accepted) after a
  clear. Legacy compute updates (`Preserve`) preserve any persisted topology
  as explicit placement — including the default-shaped
  `(1,old_vcpus,1,1)` layout — and refuse a vCPU change whose product no
  longer matches rather than silently rewriting the topology; changing or
  clearing such topology requires an explicit Core `UpdateVm` placement or
  legacy `profile: standard` update. Corrupt persisted topology dimensions
  (out of `u16` bounds, zero, or overflowing product) fail closed with a typed
  internal error. Running VMs whose placement would change are refused with
  typed unsupported before any config write or VMM call; running VMs already
  converged may persist platform metadata without changing the live VMM.
  Stop/start/respawn reuse the persisted config or projected definition
  placement, so configured fields survive restarts.
- **Restore normalization/comparison.** The snapshot config normalizer
  validates topology bounds/product and normalizes Cloud Hypervisor defaults
  (`topology` derived default `(1,max_vcpus,1,1)` and `core_scheduling = Vm`)
  to absence. Restore comparison compares the normalized `topology` and
  `core_scheduling` fields, verified by slice-1 mismatch tests: matching
  explicit values normalize equal; different topology, different core
  scheduling, Cloud Hypervisor's default `Vm` against persisted `Off`, and
  non-default explicit live values (a non-derived topology or `Off`/`Vcpu`)
  against an absent persisted opt-in all fail closed. Because the normalizer
  intentionally treats Cloud Hypervisor's derived-default topology and
  default `Vm` as equivalent to absence, those default live values normalize
  equal to an absent persisted opt-in.
- **Migration refusal in slice 1.** The control plane has no durable
  desired-state/migration carrier for these fields, and slice 1 adds no DB
  migration. `validate_migration_definition` refuses any definition with
  explicit `compute.topology` or `compute.core_scheduling` using
  `ChvError::Precondition { code: "MIGRATION_UNSUPPORTED_CPU_PLACEMENT" }`
  before destination rebuild or migration journaling. VMs without explicit
  slice-1 placement continue to migrate with unchanged semantics. This is a
  documented slice-1 gap, not a claim that placement-preserving migration is
  implemented.

### 4. Host CPU allocation rules (future slices 2–3)

These rules are normative for the follow-up slices that implement profiles
and affinity; they are **not** implemented in slice 1.

- **Exclusive durable allocation.** A profile or explicit placement that
  claims dedicated host CPUs must allocate an exact, durable host CPU set
  (and thread-sibling policy) recorded with the VM desired state and
  persisted across stop/start/respawn. The same host CPU must not be
  concurrently allocated to another VM; allocation conflicts and capacity
  exhaustion fail closed before journaling or VMM mutation. Release occurs
  only after the VM is stopped/deleted and its VMM no longer owns the CPUs.
- **Topology must match allocation.** A dedicated allocation must be
  consistent with the guest `cpus.topology` (threads/cores/dies/packages)
  and with `vcpus`/reservation ceilings. SMT sibling relationships must be
  derived from host topology evidence, not assumed. `core_scheduling = Vm` is
  emitted only when the profile semantics require/support it; it is not a
  substitute for pinning or isolation.
- **No implicit fallback.** If the scheduler/allocator cannot satisfy a
  dedicated or NUMA-aligned profile, the request is refused with a typed
  unsupported/capacity error. It is never silently downgraded to `standard`
  and never reported as placed without host evidence.
- **Legacy direct path parity.** Any future allocation must be acquired
  through the same Core authority as create/update; legacy direct paths must
  not bypass allocation or claim exclusivity.

### 5. Migration rules (future slices)

- **Destination preflight re-pin.** Before cutover, the destination must
  reserve/re-pin the required host CPUs (and NUMA/hugepage resources) using
  the destination's durable allocation state and host topology evidence.
  Failure refuses the migration before cutover; the source VM is not left
  claiming destination placement.
- **Typed profile/placement mismatch refusal.** Source and destination must
  match on resolved profile semantics (or explicit topology/core scheduling,
  affinity policy, hugepages, guest NUMA, and memory zones when added). Any
  mismatch, unsupported destination profile, or missing destination capability
  is refused preflight with a typed mismatch/precondition error; there is no
  silent fallback, re-interpretation, or dropping of placement fields.
- **No migration re-pin claim in slice 1.** Slice 1 refuses explicit
  placement migration as described above, so no re-pin path exists or is
  claimed.
- **Restore/snapshot parity.** Snapshot restore compares normalized
  `cpus.topology` and `cpus.core_scheduling` against the persisted authorized
  config and refuses mismatches; future NUMA/hugepage carriers must follow
  the same normalization/preservation/mismatch discipline.

### 6. Hugepage capacity accounting rules (future slice 2)

These rules are normative for the follow-up hugepage slice; they are **not**
implemented or claimed in slice 1.

- `memory.hugepage_size` is an explicit VM memory policy (for example 1G
  hugepages for `numa-aligned`), not inferred from topology or profile names.
- Before journaling or starting a VM, the node must verify that the requested
  hugepage page size is supported/configured on the host and that enough
  free/locked hugepages remain for the VM's full memory requirement plus any
  concurrently reserved allocations. Accounting must include durable
  reservations for stopped and starting VMs, not only currently running VMM
  RSS, so parallel starts/migrations cannot oversubscribe the pool.
- Insufficient free hugepages, unsupported page size, or conflicting memory
  policy fail closed with a typed capacity/unsupported error before VMM
  mutation. No overcommit or implicit fallback to normal pages is allowed.
- Hugepage policy and capacity reservation must persist across stop/start and
  be validated/preserved across restore and migration; destination preflight
  must prove free hugepage capacity before cutover.

### 7. ADR-052 hotplug interaction

ADR-052 remains authoritative for create-time CPU/memory reservations and
stopped/next-boot compute updates; live CPU/memory updates remain unsupported
and unadvertised.

- **Create/update consistency.** An explicit topology must multiply exactly
  to `vcpus`. If future reservations (`max_vcpus`) are added, topology must
  describe the boot topology and any hotplug expansion contract explicitly;
  it must not silently imply topology changes for added vCPUs. Stopped
  compute updates that change `vcpus` must either supply a topology with the
  matching product or clear topology; an inconsistent product is refused
  before persistence or VMM mutation.
- **No live topology mutation.** A running VM's `cpus.topology` or
  `cpus.core_scheduling` change is refused before side effects (typed
  unsupported), even when `vcpus`/memory are unchanged; the operator must
  stop the VM for next-boot application. Slice 1 never stops or restarts a VM
  implicitly.
- **Future live hotplug.** If ADR-052 live resize is ever qualified, CPU
  hotplug must not silently change host allocation or guest topology; any
  required topology/reservation transition must be explicit, journaled, and
  qualification-gated. This ADR makes no live-hotplug claim.

### 8. Slice breakdown

| Slice | Scope | Status |
|-------|-------|--------|
| 1 | ADR-055; explicit `cpus.topology` + `cpus.core_scheduling` carriers/validation/profile resolution at the boundary; Cloud Hypervisor v53 payload emission when configured; next-boot persistence, restore normalization/mismatch refusal, and explicit placement migration refusal; tests. | **Implemented in this change.** `standard` supported; `dedicated`/`numa-aligned` refused truthfully. |
| 2 | `memory.hugepage_size` and free-page/hugepage capacity accounting across stopped/starting/running VMs and migrations. | Follow-up; #1256 stays open. |
| 3 | Explicit `cpus.affinity`, exclusive durable host CPU allocation/pinning, SMT sibling policy, scheduler capability/inventory, and `dedicated` profile mapping. | Follow-up; #1256 stays open. |
| 4 | Guest `numa[]`, `memory.zones[]`, host NUMA node binding, optional 1G hugepage alignment, and `numa-aligned` profile mapping. | Follow-up; #1256 stays open. |

## Consequences

- Operators can explicitly configure guest CPU topology and core scheduling
  through the durable Core/legacy VM definition and have the exact Cloud
  Hypervisor v53 `cpus` payload emitted only when configured. Existing VMs
  and payloads remain byte-compatible when the fields are absent.
- Invalid or partial placement is rejected at the model/API boundary rather
  than surfacing as a late VMM failure; snapshot restore refuses placement
  mismatches instead of silently diverging.
- Named profiles exist in the contract, but only `standard` is usable in slice
  1. Attempting `dedicated` or `numa-aligned` fails closed with a truthful
  unsupported error, preserving the boundary for slices 2–4.
- Migration of VMs with explicit placement is refused in slice 1 because the
  control plane has no durable carrier; this is an explicit gap to close with
  a future additive migration/carrier design, not a silent data-loss path.
- Any future slice that changes allocation, hugepages, NUMA, host affinity, or
  migration placement triggers the high-risk disclosure and qualification
  evidence requirements for CPU isolation and memory accounting.
