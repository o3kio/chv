# ADR-055 — VM Performance Profiles, CPU Topology, and Core Scheduling

## Status

**Proposed — 2026-12-26.** Decision record for
[issue #1256](https://github.com/o3kio/chv/issues/1256) (Wave 4 lane L2).

**Slice 1 and slice 2 are implemented (slice 2 remains unqualified); slice
3b host CPU topology inventory and the additive CP carrier are implemented
(unadvertised and unqualified); remaining slice 3 stages and slice 4 remain
follow-ups and #1256 stays open.** The **Slice 2 design gate
amendment (2026-12-27)** is appended below; its design is implemented in
slice 2 and remains unqualified pending live nested-KVM evidence. Slice 1 adds
the explicit Cloud Hypervisor v53 knobs `cpus.topology`
(threads/cores/dies/packages) and `cpus.core_scheduling` (`Vm`/`Vcpu`/`Off`)
as additive optional VM compute fields. It defines the named profiles below
and resolves profile input at the domain/API boundary, but only `standard`
maps to a supported slice-1 configuration. `dedicated` and `numa-aligned` are
refused with a typed unsupported error instead of being mapped to weaker
knobs.

Slice 1 does **not** claim any of the following; slice-2 hugepages are
recorded in §6 and the amendment below, with explicit implementation
non-claims in
[`docs/evidence/performance-profile-slice2-1256.md`](../../evidence/performance-profile-slice2-1256.md):

- no host vCPU pinning, dedicated-CPU allocation, scheduler exclusivity,
  SMT-sibling isolation, or host scheduler capability;
- no `cpus.affinity` emission or placement;
- no hugepage-size selection, hugepage pool reservation, or free-page
  capacity accounting in slice 1 (slice 2 implements the bounded, unqualified
  hugepage policy/accounting rules below);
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
  be validated/preserved across restore and migration; the destination node's
  Core admission must prove durable reservation and free hugepage capacity
  before VMM materialization/cutover. CP shared-migration preflight is limited
  to inventory-based fast-fail as amended below.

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

## Slice 2 design gate amendment (2026-12-27)

**Status: design implemented in #1256 slice 2; unqualified; ADR status stays
Proposed and #1256 stays open.** This amendment pins the concrete contract for
§6, now implemented for non-live automated coverage only pending the nested-KVM
qualification run. The bounded execution scope, file list, carrier
confirmation, evidence matrix, and open maintainer decisions are recorded in
[`docs/plans/2026-12-27-1256-hugepages-slice2-design.md`](../../plans/2026-12-27-1256-hugepages-slice2-design.md).
The `hugepage-accounting` token is advertised by slice-2
Core-managed/core-native agents and is not a production qualification claim.
Implementation non-claims are recorded in
[`docs/evidence/performance-profile-slice2-1256.md`](../../evidence/performance-profile-slice2-1256.md).

### A. Model contract

- **Canonical field and carriers.** The explicit size is
  `memory_hugepage_size_bytes: Option<u64>` on
  `chv_common::hypervisor::HypervisorOverrides` and
  `cellhv_core_types::HypervisorTuning`. It uses `#[serde(default,
  skip_serializing_if = "Option::is_none")]`, is listed in
  `HypervisorTuning::KNOWN_FIELDS`, and is mapped 1:1 by
  `tuning_to_legacy`/`tuning_from_legacy`. The control plane column is
  `vms.hv_memory_hugepage_size_bytes`. `chv-hypervisor-api::VmConfig` carries
  it through its existing `hypervisor_overrides` field; no duplicate
  `VmConfig` field is added.
- **Wire and payload naming.** Legacy/agent JSON is
  `hypervisor_overrides.memory_hugepage_size_bytes`; Core JSON is
  `hypervisor_tuning.memory_hugepage_size_bytes`; the Cloud Hypervisor v53
  payload key is `memory.hugepage_size` (singular, unsigned bytes), matching
  the existing restore normalizer. No string size syntax, plural key, or CHV
  size suffix is accepted in the model.
- **Supported values and bounds.** Slice 2 accepts exactly `2_097_152`
  (2 MiB) and `1_073_741_824` (1 GiB), as shared `chv-common::hypervisor`
  constants. Both are positive powers of two. `memory_bytes` must be a
  positive exact multiple of the size (`pages = memory_bytes / size`). The
  model validates only this fixed supported constant set, alignment, and
  coherence; it does not inspect host architecture or hstate support. Any
  other value, a non-power-of-two, or an unaligned memory size is
  `InvalidArgument` on the input field, refused before persistence or VMM
  side effects. Other kernel hugepage hstates and architectures are out of
  slice-2 scope; a missing or unsupported host hstate/default refuses at node
  admission with `HUGE_PAGE_SIZE_UNSUPPORTED`.
- **Coherence with `memory_hugepages`.** An explicit size requires effective
  `memory_hugepages=true`. At the CP boundary, effective value resolves
  per-VM `vms.hv_memory_hugepages`, else global
  `hypervisor_settings.memory_hugepages`, else the existing default `false`.
  When true, the durable per-VM value is recorded as explicit `true` alongside
  the size. A size with effective `false` is `InvalidArgument`. Clearing
  hugepages to false must clear the size in the same update; Core validation
  requires `memory_hugepages == Some(true)` whenever the size is present.
- **Absent-field compatibility.** Absent size preserves existing serialization
  and payload bytes exactly. `memory_hugepages=true` with size absent keeps
  the historical payload (`memory.hugepages=true`, no `hugepage_size` key),
  but admission accounts it at the host default hugepage size from the fresh
  host probe (Cloud Hypervisor v53 uses `MFD_HUGETLB` without a size flag,
  i.e. the kernel default hugepage size). If that default is unavailable or
  unsupported, admission refuses typed `HUGE_PAGE_SIZE_UNSUPPORTED`.
  `memory_hugepages=false`/absent with size absent is unchanged and reserves
  nothing. No global default hugepage size is added to `hypervisor_settings` or
  profiles.
- **Profiles and live updates.** Profiles never supply, infer, or clear the
  size. `standard` is unchanged and `dedicated`/`numa-aligned` stay refused in
  slice 2. Slice 2 requires an explicit contract change to Core `UpdateVm`
  and the legacy adapter (currently both refuse every `hypervisor_tuning`
  change): `UpdateVm` may change only the coherent hugepage pair
  (`memory_hugepages` and `memory_hugepage_size_bytes`) and only for a
  non-live VM whose observed state is `Created`, `Stopped`, or `Failed` with
  no live VMM ownership and no in-flight lifecycle, migration, restore, or
  snapshot operation. Every live-VMM state, including `Running` and `Paused`,
  plus `Unknown`/transient `Starting`/`Restarting`/`Reconcile`, is refused
  typed `HUGE_PAGE_UPDATE_REQUIRES_STOPPED` (`ChvError::Precondition`) before
  persistence or VMM mutation. All other hypervisor tuning fields remain
  immutable. Core acceptance writes the definition and reservation delta in
  the same `BEGIN IMMEDIATE` transaction, and legacy-adapter/Core acceptance
  tests and the affected operation-model, journal-executor, cluster-API, and
  ADR-052 docs change atomically with the implemented contract recorded in
  `docs/specs/cellhv-core-operation-model.md` and
  `docs/specs/cellhv-core-journal-executor.md`. The direct legacy APIs that
  cannot consult Core reservation state refuse hugepage requests typed
  `FEATURE_UNAVAILABLE`/gRPC `UNIMPLEMENTED` before persistence or VMM
  effects, and explicit legacy mode advertises no `hugepage-accounting` token.
- **Mutation semantics.** The persisted/domain field remains
  `Option<u64>`, but CP/BFF update decoding uses a boundary patch DTO with
  `Option<Option<u64>>` (or equivalent explicit raw-key presence and a
  present-nullable deserializer) because plain `Option<u64>` serde cannot
  represent omitted-preserve versus JSON-null-clear. Omitted preserves, an
  integer replaces, and explicit JSON `null` clears; on create absent/null is
  unset and an integer sets the size. Validation runs before desired-state
  mutation, and BFF/CP update tests must cover omitted vs explicit `null`.

### B. Host inventory

- **Probe.** The agent enumerates
  `/sys/kernel/mm/hugepages/hugepages-<N>kB/`, treating directory presence as
  kernel support even when `nr_hugepages=0`, and strictly parses
  `nr_hugepages`, `free_hugepages`, `resv_hugepages`, and
  `surplus_hugepages`. The default size is `Hugepagesize` from
  `/proc/meminfo`, cross-checked against reported pools; unknown is `0`.
  Missing, unreadable, or malformed facts report a non-OK status and never
  fabricate pools.
- **Additive proto contract.** `proto/controlplane/control-plane-node.proto`
  gains `NodeInventory.hugepage_inventory` at additive field **21** (after
  existing `migration_tls = 20`), containing repeated pools (page size bytes
  and total/free/reserved/surplus page counts), `default_page_size_bytes`,
  `probed_unix_ms`, a status enum (`UNSPECIFIED`/`OK`/`PARTIAL`/`UNAVAILABLE`),
  and detail. `ServiceVersions.feature_capabilities` gains exact token
  `hugepage-accounting`, advertised only by slice-2 agents. The CP requires
  that exact token for every create/update requesting effective
  `memory_hugepages=true` (with or without explicit size) and every hugepage
  migration preflight; absence is a typed fail-closed refusal so an older
  agent cannot silently ignore the new key or bypass accounting. Create/update
  token absence refuses `FEATURE_UNAVAILABLE` (terminal for the operation,
  HTTP 501/gRPC `UNIMPLEMENTED`, node remains schedulable for other work)
  before desired-state mutation; shared-migration preflight token absence on
  either source or destination refuses `MIGRATION_HUGE_PAGE_UNSUPPORTED`
  before journaling; the CP never sends explicit hugepage-size fields to a
  non-advertising agent. Desired-state dispatch resolves the persisted
  hugepage columns from the raw `vms` row (including a succeeded-delete
  tombstone and deleted-id reuse that retains hugepage columns), matching
  spec construction rather than the tombstone-filtering `live_vms` view. The
  token is advertised only by slice-2
  Core-managed/core-native agents; explicit legacy authority advertises no
  token. Generated Rust is produced by the workspace build and is never
  hand-edited.
- **CP persistence and consumption.** CP migration
  `cmd/chv-controlplane/migrations/0114_vm_hugepages.sql` is confirmed for the
  follow-up: additive nullable `vms.hv_memory_hugepage_size_bytes` with a
  positive-value CHECK, plus per-node hugepage inventory and pool tables
  mirroring the `node_nfs_mounts` discipline. Accepted OK reports replace facts
  atomically; absent/non-OK reports and node tombstone withdraw/delete them so
  stale facts cannot look eligible. Freshness uses the existing 45 s
  `INVENTORY_STALE_AFTER_SECONDS` bound with future-skew handling; stale,
  withdrawn, absent, or unavailable facts refuse typed
  `HUGE_PAGE_INVENTORY_UNAVAILABLE` at admission/preflight. The CP consumes
  only persisted fresh facts for scheduling, inventory-based fast-fail, and
  operator visibility; persisted `NodeInventory` has host pool facts but no
  Core durable reservation projection, and slice 2 adds no node/Core preflight
  read endpoint. CP migration preflight therefore cannot prove free durable
  capacity; the node's live probe plus Core `BEGIN IMMEDIATE` admission
  remains the authoritative atomic gate for durable reservation capacity.

### C. Durable reservation accounting

- **No Core migration.** Reservation accounting is projected from existing
  durable Core state; no Core SQLite migration is added or assumed. Every
  non-tombstoned `vms` row definition with effective hugepage policy owns its
  pages in every power state (`Stopped`, `Created`, `Starting`, `Running`,
  `Paused`, `Failed`, restart/reconcile). Core sets `vms.deleted_at` at delete
  acceptance before runtime cleanup; that tombstone is retained runtime
  ownership, not release proof. Every tombstoned/retained `vms` row whose
  runtime delete or VMM/page release is not proven — including failed,
  interrupted, retrying, in-flight, ambiguous, or `InspectRequired` deletes —
  continues to own its pages. A release occurs only on durable cleanup/VMM-
  absence proof: a successful terminal `DeleteVm` whose runtime cleanup proves
  the VMM and its pages are gone, or an operator-resolved destructive recovery
  proving the same; unproven tombstones stay counted fail-closed. Every
  `migration_destination_staging` row in `state='staged'` on the destination
  owns a standby reservation for its staged definition, counted once per
  VM/owner and never alongside a duplicate canonical owner row; a staging-
  owned tombstone releases only after a durable cleanup transition to cleaned
  proving no VMM was materialized and no standby reservation remains, never
  merely because the tombstone exists. Accepted create/update/delete
  operations change the projection inside the same `CoreStore`
  `BEGIN IMMEDIATE` acceptance transaction that writes the definition and
  operation (a hugepage tuning update writes definition and reservation delta
  atomically); rejected operations write nothing.
- **State transitions.** Stopped VMs keep their reservation so they can
  restart. Starting/restarting/reconcile do not add a second reservation.
  Delete acceptance retains the tombstone reservation and releases only after
  durable VMM/page-release proof as above; failed or in-flight deletes retain
  the tombstone as runtime owner. Snapshot capture adds none; same-VM restore
  reuses its reservation, while a new/different restore target acquires its
  own. Migration source keeps its reservation; destination staging reserves on
  the destination node before standby VMM creation; at cutover the staging
  reservation promotes to the same canonical owner on the destination without
  double-counting, and source releases only after terminal cleanup proves the
  source VMM and its hugepage pages are gone. Shared-storage migration requires
  `source_node_id != dest_node_id` (`chv-live-migration-v1` §3.1 rule 3).
  Same-node hugepage transfer is out of slice-2 scope: the shared path forbids
  same-node source/destination, and legacy unix `local_precopy` is not a
  reservation-aware hugepage path and must fail closed for VMs with effective
  hugepage policy rather than duplicating pages without accounting. Slice 2
  makes no same-host two-owner claim.
- **Atomic revalidation.** Start/restore/standby/materialization revalidates
  inside a node-local serialized critical section with a fresh host probe and
  Core `BEGIN IMMEDIATE`: `sum(reserved_pages(size)) <= total_pages(size)`,
  and before materializing a new VMM whose pages are not already held by a
  runtime-proven live VMM, `free_pages(size) >= pages_for_this_vm`. Durable
  `observed_power_state` alone is never proof of a live VMM owner: stale
  `Running`/`Paused` after VMM death still requires fresh free pages.
  Start/reboot/resume reuse the existing reservation only when actual
  adapter/socket-owner liveness proves that VMM is still live; create,
  migration destination, fresh restore, and dead-retry restore always require
  fresh free pages. Parallel create/start/restore/standby attempts are
  serialized so only one can consume remaining capacity; each VMM
  materialization path revalidates in that node-local serialized critical
  section with a fresh host probe and Core `BEGIN IMMEDIATE` and refuses
  `HUGE_PAGE_CAPACITY_EXHAUSTED` before any VMM materialization. CP
  shared-migration preflight is limited to read-only inventory-based fast-fail
  from persisted fresh inventory facts (pool exists,
  supported size, policy match, conservative host total/free check) because
  persisted `NodeInventory` carries host pool facts but no Core durable
  reservation projection; CP preflight never claims or substitutes for durable
  capacity proof, and slice 2 adds no node/Core read-only preflight endpoint.
  The destination node's Core admission remains authoritative for the durable
  sum and free-page invariants. A legacy direct path that cannot consult Core
  reservation state refuses hugepages typed unsupported (`FEATURE_UNAVAILABLE`
  carrier) rather than bypassing accounting.
- **Typed refusals and mapping.** Model validation checks only the fixed
  supported size constants, alignment, and coherence; violations are
  `InvalidArgument` on the field and model validation does not inspect host
  architecture/hstate. Node admission/start/restore/standby uses
  `ChvError::Precondition { code, reason }` with
  `HUGE_PAGE_INVENTORY_UNAVAILABLE`, `HUGE_PAGE_SIZE_UNSUPPORTED` (including
  missing/unsupported host hstate/default), and
  `HUGE_PAGE_CAPACITY_EXHAUSTED`. Live-VM hugepage tuning updates refuse
  `HUGE_PAGE_UPDATE_REQUIRES_STOPPED`. CP create and CP-dispatched desired-
  state create/update enforce the owning node's `hugepage-accounting` token for
  effective hugepages (including the global `hypervisor_settings` default),
  explicit sizes, and post-BFF capability withdrawal; absence refuses
  `FEATURE_UNAVAILABLE` before desired-state mutation/journaling/dispatch with
  the node remaining schedulable. The authoritative CP update boundary is the
  shared BFF `/v1/vms/metadata` route mounted in the CP admin router, and its
  in-flight update guard derives terminal operation statuses and terminal
  migration phases from the shared vocabularies so `Rejected`, `Conflict`, and
  `NeedsAttention` do not block while unknown values remain fail-closed.
  Legacy direct apply/create paths refuse hugepage policy with the same
  `FEATURE_UNAVAILABLE` contract code before persistence or VMM effects.
  CP shared-migration preflight adds
  `MIGRATION_HUGE_PAGE_UNSUPPORTED`,
  `MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE`,
  `MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED`, and
  `MIGRATION_HUGE_PAGE_POLICY_MISMATCH`; every new code
  `MIGRATION_HUGE_PAGE_*` must be added to `chv-live-migration-v1` §5.1 and to
  `crates/chv-controlplane-service/src/migration.rs`
  `TERMINAL_MIGRATION_REFUSALS` with terminal-classification test coverage.
  Complete node→CP mapping:

  | Condition | Node/Core refusal | CP create/update | CP migration preflight / destination admission |
  |---|---|---|---|
  | Model unsupported size, non-power-of-two, alignment, coherence | `InvalidArgument` | same before desired-state mutation | same pre-validation |
  | Live-VM hugepage tuning transition (including Paused) | `HUGE_PAGE_UPDATE_REQUIRES_STOPPED` | same before desired-state mutation; Core revalidates | n/a |
  | Inventory absent/stale/withdrawn/non-OK | `HUGE_PAGE_INVENTORY_UNAVAILABLE` | same operation refusal before node journal/VMM effect | `MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE` |
  | Requested size or host default hstate unsupported | `HUGE_PAGE_SIZE_UNSUPPORTED` | same operation refusal | `MIGRATION_HUGE_PAGE_UNSUPPORTED` |
  | Durable sum or free-page admission exhausted | `HUGE_PAGE_CAPACITY_EXHAUSTED` | same operation refusal | `MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED` (inventory fast-fail or destination admission mapping) |
  | Source/destination policy or size diverges | n/a | n/a | `MIGRATION_HUGE_PAGE_POLICY_MISMATCH` |
  | Node lacks `hugepage-accounting` token | CP refuses before dispatch; legacy direct paths refuse typed `FEATURE_UNAVAILABLE` | `FEATURE_UNAVAILABLE` at create/update and dispatch before desired-state mutation/journaling/agent RPC (terminal op, node stays schedulable) | `MIGRATION_HUGE_PAGE_UNSUPPORTED` before journaling |

### D. Runtime, restore, migration, and unwind

- **Payload and persistence.** `process.rs` emits `memory.hugepage_size` only
  when explicitly configured; absent fields keep historical payloads
  byte-identical. Validation runs before HTTP/Cloud Hypervisor calls.
  `vm-config.json` persists the exact configured fields; next-boot updates
  under the §A non-live state contract rewrite, read back, and verify
  atomically, clearing removes the key, live-VM states including `Running`
  and `Paused` are refused before config/VMM side effects, and
  stop/start/respawn reuse persisted values only after fresh admission.
- **Restore normalization and mismatch.** The restore normalizer keeps bytes,
  singular key, power-of-two, and `hugepages=true` consistency rules, adds the
  slice-2 supported-size and alignment checks, and compares normalized config
  strictly so absent vs explicit or a different size fails closed. No
  restore-marker schema change is needed; reservation/admission revalidation
  occurs before the restore-marker write or VMM call, and failures unwind
  through existing marker phases.
- **Migration interaction and preflight.** The existing
  `memory_shared || memory_hugepages` acceptance rule is preserved unchanged
  for slice 2 (see `chv-live-migration-v1` open question 1). Hugepage policy
  including explicit size must match between source desired/runtime persisted
  config and destination definition, otherwise
  `MIGRATION_HUGE_PAGE_POLICY_MISMATCH`. Cross-node destination CP preflight
  requires the feature token on both nodes, fresh inventory, supported size,
  policy match, and inventory-based fast-fail capacity before journaling;
  refusal writes no staging and leaves the source running and reserved. The
  destination node Core admission is the authoritative durable-capacity gate;
  its pre-materialization refusal cleans staging/proven-no-VMM tombstone so
  reservations release only under the §C release proof. Same-node hugepage
  transfer is out of scope as recorded in §C.
- **Failure and unwind.** Model/CP refusals occur before desired-state
  mutation; Core admission refuses before journaling or VMM calls; post-accept
  pre-mutation staging failures release only after durable cleanup proves no
  VMM was materialized; VM delete/staging tombstones retain reservations until
  proven VMM/page release (§C). There is no implicit normal-page fallback, no
  overcommit, and no agent/CP pool resizing. Operator inspection uses additive
  node inventory facts, VM readback, and refusal reasons carrying node, size,
  required/reserved/total/free pages, and the stable typed code.
- **Non-claims.** Slice 2 does not claim same-node hugepage transfer or a
  same-host two-owner mechanism, live memory hotplug or balloon reclaim, NUMA
  binding or `memory.zones`/guest `numa[]`, CPU pinning/affinity/SMT/dedicated
  allocation, `numa-aligned` profile mapping, slices 3/4, or any
  release/qualification status.

### E. Evidence plan

Automated tests cover model coherence and absent-field bytes; Core/legacy/CP/
BFF parity; BFF and CP update omitted-vs-explicit-null-vs-integer tri-state
cases; exact Cloud Hypervisor payload JSON; restore normalization and mismatch;
sysfs and `/proc/meminfo` parsing with malformed, missing, withdrawal, and
freshness cases; reservation projection across all VM states, failed/
in-flight/ambiguous/`InspectRequired` delete tombstone retention and proven-
cleanup release, parallel starts, snapshot/restore, migration cutover dedupe,
and rollback; non-live update contract and legacy-adapter immutability/
atomicity tests (Created/Stopped/Failed accepted with reservation delta;
Running/Paused/Unknown/transient refused before persistence/config/VMM
effects); typed refusals before journaling/VMM effects including complete
node→CP code mapping, `FEATURE_UNAVAILABLE` create/update token absence and
post-withdrawal/dispatch enforcement, terminal operation-status/migration-phase
classification, legacy direct refusal, serialized concurrent materialization
capacity refusal, and new §5.1 terminal-classification coverage in
`migration.rs`; stop/start persistence; shared memory migration interaction and
capability gating; CP preflight inventory fast-fail vs node authoritative
admission; and CP `0114` repository tests.

Live nested-KVM qualification, when a host with provisioned 2 MiB/1 GiB
hugepage pools is available, records evidence in
`docs/evidence/performance-profile-slice2-1256.md` for both sizes, insufficient
capacity, parallel-start serialization, stop/start/delete semantics,
snapshot/restore preservation and mismatch refusal, cross-node migration
preservation and destination refusal (same-node hugepage transfer is out of
scope), and hugepages-only (`memory_shared=false`) migration evidence for the
open contract question. If no suitable host is available, the evidence file
records explicit non-claims and #1256 stays open; a partial run is never
recorded as qualified.

## Slice 3b implementation note (2026-12-29)

**Status: host CPU inventory and additive CP carrier implemented; slice 3
remains staged and unqualified; #1256 stays open.** This note records only the
bounded slice-3b behavior from the accepted
[`2026-12-29-1256-slice3-cpu-allocation-design.md`](../../plans/2026-12-29-1256-slice3-cpu-allocation-design.md)
and
[`2026-12-29-wave10-1256-slice3b-cpu-allocation-implementation-plan.md`](../../plans/2026-12-29-wave10-1256-slice3b-cpu-allocation-implementation-plan.md).

- **Agent probe/parser.** The agent strictly parses canonical CPU lists/ranges
  and older hex SMT bitmaps, reads `/sys/devices/system/cpu` plus per-CPU
  `online`/`topology` facts for every possible CPU (online and offline), and
  cross-checks `/proc/cmdline` isolation (`isolcpus=`, supplementary
  `nohz_full=`/`rcu_nocbs=`) with sysfs `isolated`. Any missing, malformed,
  asymmetric, contradictory, or incomplete fact produces `PARTIAL`/
  `UNAVAILABLE` with bounded detail and never fabricated records.
- **Additive proto and default-off emission.** `NodeInventory` gains
  `CpuTopologyInventory cpu_topology_inventory = 23` (field 22 is
  `compute_reservation_support`), carrying status, architecture,
  `probed_unix_ms`, bounded detail, canonical possible/online/offline/isolated
  CPU-id sets, and bounded per-possible-CPU records. Production default emits
  the field absent; only an internal default-off test gate enables it.
- **Unadvertised token.** `cpu-allocation` exists only as the
  `CPU_ALLOCATION_CAPABILITY` constant. No agent advertises it, no CP/BFF
  surface accepts affinity/dedicated placement, and no Cloud Hypervisor
  `cpus.affinity` payload or Core durable allocation projection is added by
  slice 3b.
- **Additive CP migration.** CP migration
  `0119_vm_cpu_allocation_carrier.sql` (pinned in
  `tests/fixtures/immutable-migrations.sha256`) creates exactly
  `vm_cpu_placement`, `node_cpu_inventory`, and `node_cpu_topology` with the
  accepted NULL-safe schema/CHECKs. No Core migration and no historical
  migration edit occurred.
- **Repository/ingest discipline.** Only a fully validated `OK` report
  atomically replaces inventory plus all possible-CPU rows; absent, malformed,
  `PARTIAL`, `UNAVAILABLE`, withdrawn, or node-tombstone reports withdraw CPU
  facts (cascade removes topology rows). Freshness uses the existing 45 s bound
  with future-skew refusal. The placement carrier is store/test boundary only;
  VM deletion tombstones clear its row, and absent rows remain semantically
  absent.
- **Non-claims.** Slice 3b does not implement model/API affinity or
  `dedicated` acceptance, CP desired-state/placement editing or dispatch,
  migration re-pin or `MIGRATION_CPU_*` codes, Core durable CPU ownership/
  admission, runtime pinning/respawn/restore, capability advertisement, or
  any qualification evidence. Existing `standard`/slice-1 behavior and
  `MIGRATION_UNSUPPORTED_CPU_PLACEMENT` remain unchanged until later stages.
