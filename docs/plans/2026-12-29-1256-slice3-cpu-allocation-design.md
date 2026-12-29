# #1256 Slice 3 CPU Affinity, Dedicated Allocation, and Host Topology Design Gate

**Status:** design/planning gate only (2026-12-29), **accepted by maintainer
decision 2026-12-29**. This document changes no production code,
proto/generated Rust, database migration, capability advertisement/enablement,
qualification claim, issue state, or release status.
[#1256](https://github.com/o3kio/chv/issues/1256) stays open; slices 3–4 remain
unimplemented and slice 2 remains unqualified.

**Recorded maintainer decisions (2026-12-29):** the slice-3 design gate is
accepted; one additive CP carrier migration is approved in principle at
implementation time (no Core migration, no concrete slot reserved; coordinate
with `#974`); slice 3 is scheduled only with dedicated capacity that does not
displace P0/P1 qualification lanes; slice 4 NUMA/zones is deferred; 1 GiB
hugepage and cross-node gaps stay explicit and `cpu-allocation` stays
default-off/unadvertised. See
[`2026-12-29-wave9-maintainer-decisions.md`](2026-12-29-wave9-maintainer-decisions.md)
§3.6. This decision authorizes no implementation start by itself.

**Baseline:** `origin/main@a34553a4`. Current migration heads are Core
`0020_iso_media_boot_order_operations.sql` and CP
`0116_vm_iso_media_boot_order.sql`; next free slots are Core `0021` and CP
`0117`. **No migration slot is taken or reserved by this document.**

**Authority and predecessors:** ADR-055 §4–§5 and §8 define the normative
future rules for dedicated host CPU allocation, destination re-pin, and typed
mismatch refusal; this gate pins the bounded slice-3 design before any
implementation. Inputs:

- [`docs/specs/adr/055-vm-performance-profiles.md`](../specs/adr/055-vm-performance-profiles.md)
  (slice 1 implemented; slice 2 amendment implemented and unqualified; slices
  3–4 follow-ups);
- [`2026-12-29-wave9-open-issue-analysis-and-next-phase-plan.md`](2026-12-29-wave9-open-issue-analysis-and-next-phase-plan.md)
  §9 Lane L4b, §4 shared rules, and §5 migration reservations;
- [`2026-12-27-1256-hugepages-slice2-design.md`](2026-12-27-1256-hugepages-slice2-design.md)
  and [`docs/evidence/performance-profile-slice2-1256.md`](../evidence/performance-profile-slice2-1256.md);
- [`docs/specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md`](../specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md)
  and the [B4.1 planning note](2026-12-27-1204-b4-1-create-time-reservations-planning-note.md);
- [`docs/specs/adr/016-evolve-chv-agent-into-cellhv-core.md`](../specs/adr/016-evolve-chv-agent-into-cellhv-core.md),
  [`docs/specs/adr/017-core-compatibility-invariants.md`](../specs/adr/017-core-compatibility-invariants.md),
  [`docs/specs/adr/014-api-evolution.md`](../specs/adr/014-api-evolution.md),
  and [`docs/specs/adr/050-retire-legacy-authority.md`](../specs/adr/050-retire-legacy-authority.md).

Release truth is unchanged: stable `v0.3.0`, candidate `v0.4.0-rc.23`, Stage C
window open (earliest close 2027-01-08), `qualified: false`; see
[`docs/release/status.yaml`](../release/status.yaml).

**Sequencing note:** the Wave 9 plan link above is introduced by unmerged
[PR #1333](https://github.com/o3kio/chv/pull/1333); that plan must land before
this branch merges, and this branch must be rebased after `#1333` lands. Wave
9 L4a immediate-projection work is a separate branch/PR that lands
independently; this document records it only as a Wave 9 sequencing
prerequisite and does not implement, depend on as a qualification result, or
claim it.

## 1. Scope and current truthful state

ADR-055 §4 requires exclusive durable host CPU allocation, allocation/guest
topology consistency derived from real host SMT evidence, no implicit fallback,
and legacy-path parity. ADR-055 §5 requires destination preflight re-pin, typed
profile/placement mismatch refusal, and restore normalization/mismatch parity.
This gate covers the bounded slice-3 scope only: host CPU topology/SMT
inventory, explicit `cpus.affinity[]`, exclusive per-node CPU allocation
ownership, placement/admission refusal, the `dedicated` profile gate, CP
desired-state/migration carriers, restore/migration normalization, capability
gating, and the qualification plan. Slice-4 NUMA/zones and ADR-052 live hotplug
are explicitly out of scope (§6).

### 1.1 Current implementation facts that constrain slice 3

- **Slice-1 placement model.** `chv-common::hypervisor` has strict
  `CpuTopology` (`threads_per_core`, `cores_per_die`, `dies_per_package`,
  `packages`, all four non-zero `u16`), `CoreScheduling`
  (`Vm`/`Vcpu`/`Off`), and `PerformanceProfile`
  (`standard`/`dedicated`/`numa-aligned`). `resolve_cpu_placement` supports
  only `standard`; `dedicated` and `numa-aligned` return a typed unsupported
  refusal. `ComputeSpec` in `cellhv-core-types`, legacy `VmSpec` in
  `chv-agent-core`, and `chv-hypervisor-api::VmConfig` carry optional
  `topology`/`core_scheduling`; the legacy boundary is tri-state on update,
  and resize refuses a vCPU change that breaks an explicit topology product.
- **Slice-1 payload and restore.** `build_cpus_config` in
  `crates/chv-agent-runtime-ch/src/process.rs` emits `cpus.topology` and
  `cpus.core_scheduling` only when configured (or when the legacy nested-CPU
  override synthesizes topology). The restore normalizer in
  `crates/chv-agent-runtime-ch/src/restore_marker.rs` already parses and
  normalizes `cpus.affinity[]` entries `{vcpu, host_cpus}` (strict keys,
  `u32` vcpu, non-negative host CPU integers) and compares normalized config
  strictly. However, no model field, CH create payload emission, durable
  definition carrier, or allocation/admission logic exists for affinity.
- **No host CPU topology/SMT inventory.** `NodeInventory` reports only
  `cpu_threads` (from `available_parallelism`) plus existing fields and
  slice-2 `hugepage_inventory` at field 21. It has no per-CPU online/offline
  state, possible/online/isolated lists, isolated CPUs, physical
  core/die/package ids, or SMT sibling relationships. CP `node_inventory`
  stores `architecture`, `kernel_version`, `os_release`, memory/disk/version
  columns and only an aggregate `cpu_count`; it stores no per-CPU/SMT facts,
  and there are no per-CPU inventory rows. CP freshness for node inventory is
  the existing 45 s bound.
- **No durable CPU allocation ownership.** Core `vms.definition_json` already
  carries the full `VmDefinition` (including slice-1 placement) without a Core
  schema change, but there is no `affinity`/allocation field or projection for
  exclusive host CPU sets. CP desired state has `cpu_count` and `memory_bytes`
  on `vm_desired_state` and `hv_*` tuning columns on `vms`, including slice-2
  `hv_memory_hugepages`/`hv_memory_hugepage_size_bytes`, but **no**
  `topology`, `core_scheduling`, `affinity`, or generic compute-placement
  carrier.
- **CP migration rebuild lacks placement.** `build_core_destination_definition`
  in `crates/chv-controlplane-service/src/migration_core.rs` rebuilds
  `ComputeSpec` from `cpu_count`/`memory_bytes` only. Slice 1 therefore
  refuses any definition with explicit `compute.topology` or
  `compute.core_scheduling` with
  `MIGRATION_UNSUPPORTED_CPU_PLACEMENT` in `validate_migration_definition`
  before destination rebuild or migration journaling. That refusal remains in
  force until the slice-3 carriers and re-pin path are implemented.
- **Placement authority.** `PlacementRepository` evaluates schedulability,
  freshness, storage/network/architecture constraints, anti-affinity, and
  committed vCPU/memory from live VM desired-state rows, then records
  `placement_decisions.candidate_nodes_json`/`inputs_json`. Those decision
  columns are audit evidence, not desired state, and do not carry exact CPU
  sets or durable ownership. `vms.node_id` plus `placement_generation` remain
  the single recorded placement.
- **Capability and registration.** Slice-2's `hugepage-accounting` token is
  advertised for fail-closed compatibility gating only. There is no CPU
  allocation/pinning feature token, and `HostCapabilities.live_update_vcpus` /
  `live_update_memory` remain false.

## 2. Fixed design decisions

### 2.1 Host CPU topology, SMT sibling, offline, and isolated CPU inventory

- **Agent probe.** The agent probes host CPU state at enrollment and on each
  inventory cycle using strict parsers over:
  - `/sys/devices/system/cpu/possible`, `online`, and `present` (and
    `isolated` where available) for CPU-id ranges;
  - per-CPU `/sys/devices/system/cpu/cpuN/online` where present (`cpu0`
    usually has no `online` file; its state is derived from the online list),
    plus `/sys/devices/system/cpu/cpuN/topology/thread_siblings_list`
    (older kernels: `thread_siblings`), `core_id`, `physical_package_id`,
    and `die_id` where present;
  - `/proc/cmdline` for `isolcpus=` (and `nohz_full=`/`rcu_nocbs=` as
    supplementary isolation evidence), cross-checked against the sysfs
    `isolated` list when present;
  - architecture from the existing inventory path.
- **Strict parsing and consistency.** CPU lists accept only canonical
  comma-separated ranges/ids, expand to sorted unique `u32` CPU ids, and must
  fit the bounded inventory message. Every online/offline/isolated CPU must be
  within `possible`. For an `OK` probe, **every possible CPU (online or
  offline)** must report readable `physical_package_id`, `core_id`, and a
  symmetric SMT sibling set (`smt_siblings_list`; every sibling lists back;
  sibling ids are possible CPUs); `die_id` may be absent/null. Core/die/package
  facts must not contradict sibling grouping, and online status comes from the
  online list (not inferred from topology files). Missing, unreadable,
  malformed, overlapping, asymmetric, or internally inconsistent facts for any
  online or offline possible CPU never fabricate topology: the probe reports
  `PARTIAL` or `UNAVAILABLE` with detail and withdraws previously persisted
  facts, matching the slice-2 hugepage inventory discipline. Consequently a
  probe-`OK` host has topology facts for offline SMT siblings too: an explicit
  affinity to an online CPU whose sibling is offline may quarantine that
  offline sibling and record its fingerprint entry from stored facts; if the
  offline sibling's topology is unreadable the probe is not `OK` and
  allocation fails closed with `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE`.
- **Offline and isolated CPU policy.**
  - Only **online** CPUs are ever allocatable. Offline, absent, or
    possible-but-not-online CPUs are excluded from automatic allocation and
    refused when named by explicit affinity (`CPU_AFFINITY_CPU_UNAVAILABLE`).
  - **Isolated** CPUs (`isolated`/`isolcpus`) are never chosen by automatic
    allocation (including `dedicated`) unless an operator explicitly names
    them in `cpus.affinity[]`. Explicit affinity naming an online isolated CPU
    is allowed only when full topology/sibling evidence is `OK`; it remains
    exclusively owned like any other host CPU. This prevents the allocator
    from silently consuming operator-reserved host CPUs.
  - A CPU becoming offline or an SMT/core/package topology change after
    allocation never triggers silent re-pin. Node-local materialization
    revalidation compares the fresh probe with the durable allocation
    fingerprint and refuses typed `CPU_TOPOLOGY_CHANGED` (or
    `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE`) before VMM mutation; the VM stays
    durably configured and does not silently fall back to `standard`.
- **Additive proto contract.** `proto/controlplane/control-plane-node.proto`
  gains `NodeInventory.cpu_topology_inventory` at additive field **22** (after
  `hugepage_inventory = 21`) containing: a probe status enum
  (`UNSPECIFIED`/`OK`/`PARTIAL`/`UNAVAILABLE`), `architecture`,
  `probed_unix_ms`, `detail`, possible/online/offline/isolated CPU-id
  collections, and bounded per-logical-CPU records for every possible CPU
  with CPU id, online, isolated, physical package/die/core ids (`die` absent
  when unavailable), and SMT sibling CPU-id collection (or an equivalent
  canonical sibling-group encoding). Probe `OK` requires package/core/SMT
  facts for offline possible CPUs as well as online ones (§2.1). Generated
  Rust is produced only by the later workspace build and never hand-edited.
  `ServiceVersions.feature_capabilities` reserves the exact token
  `cpu-allocation` (§2.8); this design does not advertise or enable it.
- **Failure semantics when topology is unavailable.** Absent, stale (>45 s or
  future-skewed), withdrawn, `PARTIAL`, or `UNAVAILABLE` CPU topology facts
  fail closed with `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE` for every create,
  update, placement, start, restore, standby, or migration operation that
  requests explicit affinity or `dedicated` (`compute.allocation` present).
  No such request is admitted without fresh `OK` topology evidence on the
  owning/destination node, and no request is downgraded to `standard`.
  Existing slice-1 placement-only VMs (explicit `topology` and/or
  `core_scheduling` with no affinity/allocation) keep historical validation,
  payload bytes, and behavior and require neither the new token nor CPU
  topology inventory. VMs with no affinity/dedicated placement keep
  historical behavior and payload bytes and do not require the new token or
  topology facts.

### 2.2 Explicit `cpus.affinity[]`, durable allocation record, and validation

- **Exact durable Core fields.** `ComputeSpec` (in `cellhv-core-types`, stored
  in `VmDefinition.compute`, journal payloads, and `vms.definition_json`)
  gains one additive optional field:
  `allocation: Option<CpuAllocation>` with
  `#[serde(default, skip_serializing_if = "Option::is_none")]` and strict
  nested `#[serde(deny_unknown_fields)]`:
  - `CpuAllocation` fields, all required when the object is present:
    - `mode: CpuAllocationMode`, exact kebab-case JSON enum values
      `"explicit"` or `"exclusive"`. This is an allocation-policy
      discriminator, **not** a persisted performance-profile name:
      `dedicated` resolves to `exclusive`; explicit `cpus.affinity[]` resolves
      to `explicit`. `standard` produces no `allocation` object.
    - `assignments: Vec<CpuAffinity>`, sorted strictly by ascending `vcpu`,
      with exactly `vcpus` entries covering `0..vcpus-1`.
    - `quarantined_host_cpus: Vec<u32>`, sorted unique host CPU ids disjoint
      from assigned CPUs and equal to the SMT-sibling closure of assigned CPUs
      minus assigned CPUs.
    - `topology_fingerprint: CpuTopologyFingerprint`, the durable host
      topology snapshot for every assigned and quarantined CPU used to detect
      drift on restart, respawn, restore, and destination preflight.
  - `CpuAffinity` is the strict Cloud Hypervisor-compatible object
    `{"vcpu": u32, "host_cpus": [u32]}` (unknown keys rejected). Slice 3
    accepts **exactly one host CPU per vCPU** (`host_cpus.len() == 1`); empty,
    multi-CPU/cpuset-mask, duplicate, and out-of-range values are refused
    `InvalidArgument` at `compute.allocation.assignments`, never split or
    partially interpreted. Host CPU ids must be unique across all entries.
  - `CpuTopologyFingerprint` is a strict object
    `{"architecture": "x86_64"|"aarch64", "cpus": [...]}`. `cpus` has exactly
    one entry for each host CPU in
    `assignments.host_cpus ∪ quarantined_host_cpus`, sorted ascending by
    `host_cpu`. Each entry
    `{"host_cpu": u32, "package_id": u32, "die_id": u32|null, "core_id": u32,
    "smt_siblings": [u32]}` uses fresh probe facts; `die_id` is `null` only
    when the host sysfs does not expose it (never fabricated), and
    `smt_siblings` is sorted unique including self. Offline quarantined
    siblings are never omitted or left without facts: a probe-`OK` host
    supplies their topology facts per §2.1, and each occupies a fingerprint
    entry like every other assigned/quarantined CPU; missing facts make the
    probe non-`OK` and refuse `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE`. No raw
    Cloud Hypervisor JSON/config blob or profile name is persisted.
  - The legacy `VmSpec` and API input surface accepts optional
    `affinity` (and the named `profile` input already present), and
    `chv-hypervisor-api::VmConfig` gains optional `affinity` so the runtime
    can emit Cloud Hypervisor `cpus.affinity[]`. Boundary resolution converts
    explicit affinity/`dedicated` input into the typed `ComputeSpec.allocation`
    fields; `VmConfig` carries only the CH-visible `affinity` mapping.
  - **Absent-byte compatibility:** definitions with no `allocation` omit the
    key entirely. Existing slice-1 `topology`/`core_scheduling`-only and
    `standard` definitions deserialize unchanged and re-serialize
    byte-identically; `allocation` appears only for placement-bearing VMs.
    Existing `topology` and `core_scheduling` encodings and absence behavior
    are unchanged.
- **Ownership and persistence representation.**
  - Ownership is not stored as a forgeable field inside `CpuAllocation`.
    The node-local Core projection derives the owner from the durable row
    identity `(node_id, owner_kind, vm_id)`, where `owner_kind` is `canonical`
    for a non-tombstoned `vms` row or `migration_destination_staging` for a
    `migration_destination_staging` row in `state='staged'`. The owned host
    CPU set is `assignments.host_cpus ∪ quarantined_host_cpus`; overlapping
    owned sets from different owners are never summed or silently shared and
    refuse `CPU_ALLOCATION_CONFLICT`.
  - `ComputeSpec.allocation` is authoritative in the Core durable definition
    (`vms.definition_json` for canonical ownership and
    `migration_destination_staging.definition_json` for destination staging).
    No Core SQLite migration or separate Core allocation table is needed: the
    projection scans these existing durable definitions and validates their
    fingerprints, quarantine closure, and ownership uniqueness. A projection
    cache, if added later, is never authoritative.
  - `vm-config.json` persists the exact CH-visible `cpus.affinity[]` mapping
    (plus existing `cpus.topology`/`cpus.core_scheduling`) for next-boot
    restart/reconciliation; `mode`, `quarantined_host_cpus`, and
    `topology_fingerprint` remain in the Core durable definition and are
    revalidated against fresh host probe/inventory before every
    materialization. Restore snapshots carry CH `cpus.affinity[]` only; Core
    restore admission compares it to `ComputeSpec.allocation.assignments` and
    validates `mode`/quarantine/fingerprint from the durable definition.
  - **CP carrier separation:** the CP desired-state migration carrier stores
    portable semantics (`topology`, `core_scheduling`, `mode`, and exact
    `affinity` ids for `explicit`) and does not store node-local quarantine or
    fingerprint; destination preflight computes the destination resolved
    allocation/fingerprint before the destination definition is built and
    persisted in the migration preflight report (§2.6).
- **vCPU and CPU-id bounds.**
  - `vcpus` remains bounded by `MAX_SUPPORTED_VCPUS` (8192 on x86_64 Linux,
    255 elsewhere). Every `vcpu` id must be `< vcpus`; if `allocation` is
    present, assignments cover `0..vcpus-1` exactly once with no omitted,
    duplicate, or out-of-range vCPU.
  - Every named host CPU must be in the fresh `OK` host inventory, online,
    and within the reported possible/online CPU set and architecture/system
    CPU-id bounds. Offline, absent, unknown, duplicate, or cross-entry
    repeated host CPU ids refuse typed validation/precondition errors rather
    than being ignored.
  - Total distinct allocated+quarantined host CPUs is bounded by the probed
    possible CPU count and the vCPU cap; per-entry cardinality is exactly one.
    The model enforces finite size limits so hostile arrays cannot exhaust
    memory, and node admission enforces host-specific availability.
- **Topology, core scheduling, and SMT/hyperthread rules.**
  - Explicit topology must still satisfy slice-1 rules (non-zero dimensions,
    x86_64 `threads_per_core <= 2`, aarch64 `dies_per_package == 1`, exact
    product `== vcpus`). Additionally, any allocation-bearing definition
    (`allocation` present, `mode="explicit"` or `"exclusive"`) requires
    `threads_per_core` in `{1, 2}` on **all** architectures; an aarch64
    allocation-bearing topology with `threads_per_core > 2` is refused
    `InvalidArgument` at `compute.topology` because slice-3 sibling pairing
    defines only 1- or 2-thread cores (slice-1 topology **without**
    `allocation` retains the historical x86-only `threads_per_core` bound).
    For `mode="exclusive"`, topology and
    `core_scheduling="Vm"` are mandatory, guest topology must match the §2.5
    flattened layout (`packages=1`, `dies_per_package=1`, `threads_per_core`
    1 or 2, `cores_per_die = vcpus / threads_per_core`), and assignments must
    implement that layout's sibling pairing; `mode="explicit"` permits absent
    topology (historical guest default) or any valid slice-1 topology.
    Guest SMT sibling pair mapping is deterministic:
    when `threads_per_core == 2`, guest sibling vCPUs are `(2k, 2k+1)` (the
    thread dimension is innermost, matching CH topology), and each pair must
    map to two distinct host sibling threads in the same physical core per
    fresh `smt_siblings` inventory. Mapping a guest sibling pair to different
    physical cores, the same host thread, or non-sibling host threads is
    refused `InvalidArgument` at `cpus.affinity`; the second sibling is never
    reassigned elsewhere. When `threads_per_core == 1` (or topology is absent
    with explicit affinity), each vCPU maps to one host thread and every SMT
    sibling of that host thread is quarantined, never assigned to another
    vCPU of the same VM.
  - Slice 3 enforces **SMT-sibling isolation**: `quarantined_host_cpus` is the
    exact sibling closure required by §2.3; cross-VM sharing of any assigned
    or quarantined CPU refuses `CPU_ALLOCATION_CONFLICT`. A sibling may be
    used by the same VM only through a valid `threads_per_core == 2` guest
    sibling pair above; otherwise it is quarantined. Every fingerprint entry
    must be internally consistent (`smt_siblings` symmetric/closed, assigned
    CPUs' siblings all present in the union, quarantine exact).
  - `core_scheduling` remains an independent explicit Cloud Hypervisor knob
    for allocation-bearing placement; it is never treated as a substitute for
    pinning or SMT isolation. For allocation-bearing requests, `Vm` grouping
    is accepted only with a topology/affinity shape the host inventory can
    support; no unqualified `core_scheduling` claim is added. **Slice-1
    compatibility:** explicit `core_scheduling` without `allocation` (and
    explicit topology without `allocation`) remains historical slice-1
    behavior, requires no new token or CPU topology inventory, and emits the
    same payload bytes as before.
  - Explicit `cpus.affinity` is permitted without an explicit topology (guest
    default topology remains absent); SMT pairing validation applies when an
    explicit topology declares threads, and always when `dedicated` resolves
    to `exclusive`. Mixing a named profile with explicit `topology`,
    `core_scheduling`, or `affinity` is refused `InvalidArgument` before any
    side effect, extending ADR-055 §1's mutual-exclusion rule to affinity.
- **Allocation-mode semantics for create/update/restore/migration.**
  - **Create:** explicit `cpus.affinity[]` resolves to `mode="explicit"` with
    exact requested host CPU ids; once `dedicated` is enabled,
    `profile="dedicated"` resolves to `mode="exclusive"` with the
    deterministic derived topology/affinity in §2.5. `standard` creates no
    allocation. Node admission computes and persists the resolved
    `assignments`, `quarantined_host_cpus`, and `topology_fingerprint` in the
    same acceptance transaction that writes the definition.
  - **Update:** updates are stopped/next-boot only and replace all placement
    fields atomically. Omitted placement preserves current fields; explicit
    `affinity` request replaces allocation with `mode="explicit"`; full
    `dedicated` request replaces with `mode="exclusive"`; `profile="standard"`
    clears topology, core_scheduling, and allocation together. Clearing only
    explicit affinity (`affinity: null`) removes allocation while leaving
    separately persisted slice-1 topology/core_scheduling intact unless they
    are also cleared/replaced. The server-set `mode` discriminator is never
    independently patched by the client and cannot flip between `explicit`
    and `exclusive` without the matching full create/update request. A
    stopped `vcpus` change must preserve or replace a coherent placement or
    clear it; node admission recomputes fingerprint/quarantine.
  - **Restore:** both modes preserve the exact durable snapshot allocation on
    the owning node; slice 3 does **not** re-pin during snapshot restore.
    Normalized snapshot `cpus.affinity[]` must equal
    `allocation.assignments`; topology/core_scheduling must match existing
    normalized rules; fresh probe must match `topology_fingerprint`, sibling
    closure, and online assigned CPUs. Mismatch refuses before marker write or
    VMM call (`BOOT_SNAPSHOT_MISMATCH` for normalized config mismatch,
    `CPU_TOPOLOGY_CHANGED` for host/topology drift, and typed
    availability/admission codes otherwise). Restoring a placement-bearing
    snapshot to a different VM/node target refuses typed unsupported rather
    than re-pinning under either mode.
  - **Migration:** `mode` is the sole discriminator for re-pin semantics:
    `explicit` requires the destination to preserve the exact host CPU ids
    and mapping; `exclusive` permits the destination to select a different
    equivalent host CPU set via the §2.5 deterministic allocator while
    preserving resolved topology, `core_scheduling`, and SMT/isolation policy.
    Neither mode falls back to `standard` or loses its mode in destination
    rebuild/restore validation.
- **Interaction with `max_vcpus`/ADR-052 B4 reservations.** B4.1 is not
  implemented in the baseline (its §6 rulings were recorded 2026-12-29, but
  implementation remains separately gated). Slice 3 must not assume it. Until
  an approved B4 implementation defines the hotplug ceiling/affinity
  contract, any create/update carrying an affinity/dedicated placement together
  with a reservation ceiling above boot `vcpus` is refused typed
  `CPU_AFFINITY_RESERVATION_UNSUPPORTED` (or `FEATURE_UNAVAILABLE` if the
  reservation field itself is unavailable) before persistence/VMM effects; no
  allocation is silently sized only to boot vCPUs. If B4.1 later lands first,
  slice 3 must allocate/preserve the full reservation ceiling explicitly or
  refuse; live CPU hotplug remains unsupported and unadvertised.
- **Interface update tri-state.** Where CP/BFF or legacy update boundaries
  expose explicit placement knobs, omitted preserves, explicit JSON `null`
  clears, and a present value replaces. Validation runs before desired-state
  mutation or VMM call. Explicit affinity/resize changes follow the
  stopped/next-boot contract in §2.3.

### 2.3 Durable per-node exclusive CPU allocation ownership

- **Carrier and projection without a Core migration.** Core keeps
  `VmDefinition` in `vms.definition_json`; the additive
  `ComputeSpec.allocation: Option<CpuAllocation>` record (`mode`,
  `assignments`, `quarantined_host_cpus`, `topology_fingerprint`, exact
  encoding in §2.2) is sufficient for Core durable ownership and fingerprint
  validation, so **no Core SQLite migration is planned**. The node-local Core
  store projects exclusive CPU ownership by node from `vms.definition_json`
  and `migration_destination_staging.definition_json`, mirroring the slice-2
  hugepage projection; ownership is the durable row identity plus the
  assigned+quarantined CPU set, and no cache is authoritative:
  - every non-tombstoned `vms` row with `compute.allocation` (explicit affinity
    or `dedicated`/`exclusive` placement) owns its assigned host CPU set
    **and quarantined SMT siblings** in every power state (`Created`,
    `Stopped`, `Starting`, `Running`, `Paused`, `Failed`, `Unknown`,
    restart/reconcile);
  - stop does **not** release allocation (the VM must be restartable without
    another VM stealing its CPUs); an accepted non-live update that clears or
    changes placement releases/reallocates only inside the same `BEGIN
    IMMEDIATE` acceptance transaction after VMM-absence proof;
  - every tombstoned/retained row whose terminal `DeleteVm` runtime cleanup or
    VMM release is not proven — including failed, interrupted, retrying,
    in-flight, ambiguous, or `InspectRequired` deletes — retains its CPU
    allocation fail-closed until durable cleanup proves no VMM owns the CPUs;
  - every `migration_destination_staging` row in `state='staged'` on the
    destination owns its staged CPU allocation (counted once per VM/owner, not
    alongside a duplicate canonical row); at cutover it promotes to the
    canonical owner without double-counting; source allocation releases only
    after terminal cleanup proves the source VMM is gone; pre-VMM rollback
    releases only after a durable staging cleanup transition proving no VMM
    was materialized.
  - The durable allocation record stores the exact resolved host CPU set and
    the topology/sibling fingerprint used at allocation so restart/respawn/
    restore/migration can validate identity and fail closed on drift rather
    than re-deriving a different placement from changed topology.
- **Node-local atomic admission.** All allocation, update, start/respawn,
  restore, standby, and delete-release transitions revalidate inside a
  node-local serialized critical section using a fresh full CPU topology probe
  plus Core `BEGIN IMMEDIATE` (and together with hugepage admission when both
  apply so a partial failure reserves neither):
  - compute allocatable CPUs as fresh online CPUs minus other owners'
    assigned CPUs and quarantined siblings (excluding only the acting VM's own
    retained allocation where reuse is legitimate); allocation candidates
    exclude any core whose sibling group intersects another owner's
    assigned/quarantined CPUs; an explicit requested set plus its sibling set
    must be fully available, otherwise refuse `CPU_ALLOCATION_CONFLICT`; a
    `dedicated` request that exceeds available compatible cores/threads
    refuses `CPU_CAPACITY_EXHAUSTED`; never
    overcommit, never share a host CPU or SMT sibling with another owner, and
    never silently drop a requested CPU or fall back to `standard`;
  - the `dedicated` auto allocator follows the exact deterministic §2.5
    eligible-core sort, physical-core-first/SMT-pair fallback, and
    sibling-pair assignment algorithm; it records the exact chosen
    assignments, quarantine closure, and fingerprint, and failure to build a
    set matching the requested layout refuses `CPU_CAPACITY_EXHAUSTED`
    before journal/VMM (no NUMA binding claim);
  - accepted create/update/delete writes the definition and allocation delta
    atomically; rejected admission writes nothing and never journals an
    operation or materializes a VMM;
  - create/start/restore/retry/standby materialization always require the
    fresh admission; a runtime-proven live VMM may reuse its existing
    allocation only for supervised resume/reboot of that same owner, and a
    durable `Running`/`Paused` row with a dead/missing VMM still requires fresh
    topology/admission proof rather than trusting stale observed state;
  - a legacy direct path that cannot consult Core allocation state refuses
    explicit affinity/dedicated typed `FEATURE_UNAVAILABLE` before persistence
    or VMM effects instead of bypassing exclusivity.
- **Lifecycle update rules.** Only non-live VMs (`Created`, `Stopped`, or
  `Failed` with no live VMM ownership and no in-flight lifecycle, migration,
  restore, or snapshot operation) may change topology/core_scheduling/affinity
  or dedicated placement. `Running`, `Paused`, `Unknown`, and transient
  `Starting`/`Restarting`/`Reconcile` refuse typed
  `CPU_AFFINITY_UPDATE_REQUIRES_STOPPED` before persistence/config/VMM
  mutation, even when `vcpus`/memory are unchanged. A stopped `vcpus` update
  must supply/retain a coherent topology and affinity product or clear
  placement; it is never silently rewritten. Stop/start/respawn reuses the
  persisted/durable placement after fresh admission, preserving exact pinned
  CPU ids and topology across agent/CP restarts.

### 2.4 Scheduler/placement admission and typed refusal mapping

- **Pre-journal placement gate.** For any placement-bearing request
  (`compute.allocation` present: explicit affinity or exclusive/dedicated),
  CP placement must not select a node unless it has fresh `OK` CPU topology
  inventory, an advertising capability gate (`cpu-allocation`, §2.8), enough
  compatible online CPUs/cores, and compatible topology/architecture; explicit
  affinity ids must exist online on the candidate node. Because CP does not
  itself own durable per-node Core CPU allocation state, slice-3 implementation
  adds a bounded **read-only node Core preflight** (or equivalent
  authoritative check) that returns current topology/allocation projection for
  placement; CP uses it to refuse conflict/capacity before writing CP desired
  state, an operation row, or an agent dispatch. Node-local Core acceptance
  revalidates atomically inside `BEGIN IMMEDIATE` and remains the final
  authority. A CP refusal writes no operation/journal, no desired-state
  mutation, and no VMM/standby effect; the source/VM remains unchanged and the
  node remains schedulable for unrelated work.
- **No silent fallback.** If explicit node placement, topology, affinity IDs,
  SMT policy, or `dedicated` semantics cannot be satisfied, the operation is
  refused with a typed error. It is never silently downgraded to `standard`,
  never stripped of placement fields, never moved to a non-participating node,
  and never accepted then left unpinned. `least-allocated` placement may
  choose another eligible node only before any desired-state/operation journal
  is written, and only between nodes that satisfy the full requested
  semantics; explicit placement has no fallback.
- **Typed codes.** Model validation uses `InvalidArgument` on the named field
  (`compute.allocation.assignments`, `compute.topology`,
  `compute.core_scheduling`, `compute.profile`, or the update patch carrier).
  Node/Core admission and restores use
  `ChvError::Precondition { code, reason }`. Proposed exact codes for
  implementation (added to error/contract docs and tests atomically):

  | Condition | Model / Node/Core refusal | CP create/update/placement | CP migration preflight / destination admission |
  |---|---|---|---|
  | Malformed/partial/out-of-range/duplicate affinity, count/id bounds, incomplete vCPU coverage, topology product mismatch, or SMT pairing mismatch | `InvalidArgument` on field | same before desired-state mutation | same `InvalidArgument` pre-validation before journaling |
  | CPU topology inventory absent, stale, withdrawn, non-OK, or malformed | `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE` | same refusal before CP desired-state/journal/dispatch | `MIGRATION_CPU_INVENTORY_UNAVAILABLE` |
  | Named CPU offline/unknown/unavailable for explicit ids | `CPU_AFFINITY_CPU_UNAVAILABLE` | same refusal before mutation/journal | `MIGRATION_CPU_PLACEMENT_MISMATCH` |
  | Host topology/architecture cannot realize requested guest topology or placement | `CPU_TOPOLOGY_UNSUPPORTED` | same refusal before mutation/journal | `MIGRATION_CPU_UNSUPPORTED` |
  | Exclusive CPU/sibling already owned by another VM/staging | `CPU_ALLOCATION_CONFLICT` | same refusal before mutation/journal | `MIGRATION_CPU_CAPACITY_EXHAUSTED` |
  | Insufficient compatible online host CPUs/cores | `CPU_CAPACITY_EXHAUSTED` | same refusal before mutation/journal | `MIGRATION_CPU_CAPACITY_EXHAUSTED` |
  | Live-VM placement/affinity update | `CPU_AFFINITY_UPDATE_REQUIRES_STOPPED` | same precondition before desired-state mutation; Core revalidates | n/a |
  | Allocated topology/CPU disappeared or changed after allocation | `CPU_TOPOLOGY_CHANGED` | propagated operation refusal before VMM materialization | `MIGRATION_CPU_PLACEMENT_MISMATCH` |
  | Affinity/dedicated combined with unsupported reservation ceiling | `CPU_AFFINITY_RESERVATION_UNSUPPORTED` | same before mutation/journal | `MIGRATION_CPU_RESERVATION_UNSUPPORTED` |
  | Node lacks `cpu-allocation` token or capability withdrawn, or legacy direct path | legacy/direct typed `FEATURE_UNAVAILABLE` | `FEATURE_UNAVAILABLE` before desired-state mutation/journal/agent RPC (terminal op, HTTP 501/gRPC `UNIMPLEMENTED`, node stays schedulable) | `MIGRATION_CPU_UNSUPPORTED` before journaling |
  | Source/destination semantic placement diverges or explicit ids unavailable on destination | n/a | n/a | `MIGRATION_CPU_PLACEMENT_MISMATCH` |

  The complete proposed migration refusal set is:
  - `MIGRATION_CPU_UNSUPPORTED` — absent/withdrawn/gate-closed
    `cpu-allocation` capability on either node, CP/agent missing slice-3
    support, unsupported host architecture/topology realization, or
    unsupported migration path;
  - `MIGRATION_CPU_INVENTORY_UNAVAILABLE` — source/destination CPU topology
    inventory absent, stale (>45 s or future-skewed), withdrawn, or
    non-OK/`PARTIAL`/`UNAVAILABLE`, or node admission reports
    `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE`;
  - `MIGRATION_CPU_CAPACITY_EXHAUSTED` — destination allocation conflict or
    insufficient compatible online host CPUs/cores (Node/Core
    `CPU_ALLOCATION_CONFLICT` or `CPU_CAPACITY_EXHAUSTED`);
  - `MIGRATION_CPU_PLACEMENT_MISMATCH` — source/destination semantic placement
    divergence (`mode`, topology, `core_scheduling`, SMT policy), explicit
    destination ids unavailable, or destination topology/fingerprint drift
    (`CPU_TOPOLOGY_CHANGED`);
  - `MIGRATION_CPU_RESERVATION_UNSUPPORTED` — placement-bearing definition
    combined with an unsupported reservation ceiling.

  All five `MIGRATION_CPU_*` codes must be added to
  `docs/specs/contracts/chv-live-migration-v1.md` §5.1 and to
  `crates/chv-controlplane-service/src/migration.rs`
  `TERMINAL_MIGRATION_REFUSALS` with terminal-classification tests (asserting
  membership and no retry-budget spend) so none spends retry budget. The
  existing slice-1 `MIGRATION_UNSUPPORTED_CPU_PLACEMENT` remains in force
  until implementation replaces the refusal path; new code must not emit it
  as a fallback descriptor for implemented placement migration.

### 2.5 Named `dedicated` profile resolution gate

- `standard` remains unchanged and resolves to both slice-1 knobs absent and
  no affinity/allocation; it never clears implicit behavior or touches host
  CPU ownership without an update.
- `numa-aligned` remains refused typed unsupported in slice 3 (slice-4 scope:
  guest `numa[]`, `memory.zones[]`, host NUMA binding, 1 GiB alignment).
- `dedicated` **must remain refused with the existing typed unsupported
  result** until a single reviewed implementation slice has landed its full
  semantics: host topology/SMT inventory and offline/isolated handling,
  exclusive durable allocation/pinning for every vCPU, matching explicit guest
  topology, `core_scheduling = Vm`, SMT-sibling isolation/quarantine,
  placement/admission/refusal, lifecycle/update/restore ownership, CP carriers,
  and migration preflight/re-pin/mismatch. Partial implementation must not map
  `dedicated` onto weaker knobs.
- Once full semantics are implemented, `dedicated` resolves into the durable
  allocation representation as follows; the profile name is never persisted.
  It records `mode="exclusive"`, `core_scheduling="Vm"`, derived
  guest topology, exact `assignments`, `quarantined_host_cpus`, and
  `topology_fingerprint` (§2.2). Updates with a profile replace/clear all
  placement fields atomically (`standard` clears; `dedicated` replaces;
  combined explicit fields refused). **Deterministic derivation and
  sibling-pair algorithm:**
  1. Build eligible host physical cores from the fresh `OK` probe's canonical
     `smt_siblings` groups. A core is eligible only when every sibling in its
     group is online, none is isolated, and **no host CPU in its sibling
     group is assigned or quarantined by another owner** (the acting VM's own
     retained allocation may be excluded from the other-owner set only for
     legitimate same-owner reuse per §2.3); sort eligible cores by
     `(min sibling host_cpu id, sorted sibling host_cpu ids)` ascending.
  2. Prefer one vCPU per distinct physical host core (`threads_per_core = 1`):
     if there are at least `vcpus` eligible cores, take the first `vcpus`
     sorted cores, assign the lowest host CPU id of each selected core in
     order to vCPUs `0..vcpus-1`, quarantine every other sibling of each
     selected core, and derive `CpuTopology { threads_per_core: 1,
     cores_per_die: vcpus, dies_per_package: 1, packages: 1 }`.
  3. Otherwise, only if `vcpus` is even, prefer SMT packing when enough
     eligible cores each have at least two siblings: if there are at least
     `vcpus/2` eligible cores with `smt_siblings.len() >= 2`, take the first
     `vcpus/2` such cores; in each selected core sort sibling CPU ids
     ascending, assign the lowest two to guest sibling vCPUs `(2k, 2k+1)`
     with the lower host CPU id on even `2k`, quarantine every remaining
     sibling of the selected cores, and derive `CpuTopology {
     threads_per_core: 2, cores_per_die: vcpus/2, dies_per_package: 1,
     packages: 1 }`.
  4. Otherwise refuse `CPU_CAPACITY_EXHAUSTED` before journaling/VMM
     mutation; never flatten to `standard` or choose a partial core layout.
     Guest package/die dimensions are deliberately flattened to 1 because
     slice 3 makes no host NUMA/package-binding claim; host package/die/core
     ids remain in the fingerprint for stable drift validation. The selected
     assignments and quarantine closure determine the fingerprint entries.
- **Constrained destination re-pin (`mode="exclusive"` migration):**
  destination migration does **not** run the preference algorithm above,
  because it must preserve the source guest-visible `topology` from the CP
  carrier. CP/destination preflight validates that the required topology has
  `packages=1`, `dies_per_package=1`, `threads_per_core` in `{1, 2}`,
  `cores_per_die = vcpus / threads_per_core`, and `core_scheduling="Vm"`;
  otherwise refuse `MIGRATION_CPU_PLACEMENT_MISMATCH`/`MIGRATION_CPU_UNSUPPORTED`.
  Build eligible cores with the same fresh `OK` probe, all-siblings-online,
  non-isolated, and other-owner exclusion rules from step 1. Then:
  - required `threads_per_core = 1`: select the first `cores_per_die` eligible
    cores (any sibling count) in step-1 order, assign each selected core's
    lowest host CPU id to vCPUs `0..cores_per_die-1`, and quarantine every
    remaining sibling;
  - required `threads_per_core = 2`: select the first `cores_per_die` eligible
    cores with `smt_siblings.len() >= 2` in step-1 order, assign each selected
    core's two lowest sorted sibling CPU ids to guest sibling vCPUs
    `(2k, 2k+1)`, and quarantine every remaining sibling.
  There is no width fallback: insufficient eligible cores for the required
  exact layout refuses `MIGRATION_CPU_CAPACITY_EXHAUSTED` before journaling or
  staging, leaving the source running/owned. The destination records the
  selected assignments, quarantine closure, and destination fingerprint.
- Resolution does not imply enablement or qualification: with the capability
  gate closed (§2.8), a `dedicated` request that would resolve still refuses
  `FEATURE_UNAVAILABLE` before journaling/VMM mutation and never falls back.

### 2.6 CP desired-state and migration carrier decision

**Decision: existing JSON carriers do not suffice for CP desired state; an
additive CP migration will be required before slice-3 implementation. The
2026-12-29 maintainer decision approves this CP additive carrier migration in
principle at implementation time (no Core migration; no concrete slot is
reserved now). The exact schema below is pinned, and slice 3b must take the
then-next free CP slot when implementation is scheduled, coordinate with
`#974`'s CP migration requirement, update the migration table, and pin the
immutable migration before use.**

- **Core carrier suffices without a migration.** Core `vms.definition_json`
  already persists the full `VmDefinition`; the additive optional
  `ComputeSpec.allocation` record (`mode`, `assignments`,
  `quarantined_host_cpus`, `topology_fingerprint`) defined in §2.2 preserves
  existing rows and serialization bytes, and durable CPU ownership is
  projected from existing durable Core rows plus migration staging/tombstones.
  **No Core migration is planned**; if implementation later proves one
  necessary, stop and request a separate reservation rather than taking Core
  `0021` silently.
- **Why existing CP JSON is insufficient.** CP has no durable placement
  carrier beyond scalar `vm_desired_state.cpu_count`/`memory_bytes` and `vms`
  tuning columns. `placement_decisions.inputs_json`/`candidate_nodes_json`
  are immutable audit records for past decisions and must not be promoted into
  desired-state authority. `boot_order_json` is a boot-order-specific column
  on `vm_desired_state`, not a general compute carrier. `node_inventory` has
  only aggregate `cpu_count` (plus architecture/kernel/os/memory/disk/version
  metadata) and stores no per-CPU/SMT facts. `build_core_destination_definition`
  therefore cannot rebuild slice-1 topology/core scheduling or slice-3
  placement, and migrated/created VMs would lose exact placement semantics if
  JSON were shoehorned into audit rows.
- **Pinned CP additive migration design (not authored or reserved here).**
  The future slice-3 implementation PR, when scheduled with dedicated capacity,
  must take the then-next free CP slot at that time (baseline head is `0116`,
  so `0117` only if no other lane such as `#974` reserves it first), coordinate
  with `#974`, update the phase-D migration table, and add the following
  additive schema; it must not edit any historical migration or pinned hash:
  - **Per-VM placement table** `vm_cpu_placement` (one row per VM only when
    placement is present; absent row means no placement for pre-change rows):

    ```sql
    CREATE TABLE vm_cpu_placement (
        vm_id TEXT PRIMARY KEY REFERENCES vms(vm_id) ON DELETE CASCADE,
        topology_json TEXT CHECK (
            topology_json IS NULL OR (
                json_valid(topology_json)
                AND json_type(topology_json) = 'object'
                AND length(topology_json) <= 512
            )
        ),
        core_scheduling TEXT CHECK (
            core_scheduling IS NULL OR core_scheduling IN ('Vm', 'Vcpu', 'Off')
        ),
        allocation_mode TEXT CHECK (
            allocation_mode IS NULL OR allocation_mode IN ('explicit', 'exclusive')
        ),
        affinity_json TEXT CHECK (
            affinity_json IS NULL OR (
                json_valid(affinity_json)
                AND json_type(affinity_json) = 'array'
                AND length(affinity_json) <= 1048576
            )
        ),
        CHECK (
            topology_json IS NOT NULL
            OR core_scheduling IS NOT NULL
            OR allocation_mode IS NOT NULL
        ),
        CHECK (
            CASE
                WHEN allocation_mode IS NULL THEN affinity_json IS NULL
                WHEN allocation_mode = 'explicit' THEN affinity_json IS NOT NULL
                WHEN allocation_mode = 'exclusive' THEN
                    affinity_json IS NULL
                    AND topology_json IS NOT NULL
                    AND core_scheduling IS NOT NULL
                    AND core_scheduling = 'Vm'
                ELSE 0
            END
        )
    );
    ```

    `topology_json` is the exact strict `CpuTopology` object
    (`threads_per_core`, `cores_per_die`, `dies_per_package`, `packages`);
    `core_scheduling` is the exact PascalCase enum; `affinity_json` is the
    sorted exact `Vec<CpuAffinity>` mapping and is present only for
    `allocation_mode='explicit'`. The cross-column predicate is NULL-safe via
    `CASE` and explicit null checks so both `allocation_mode IS NULL` with
    non-null `affinity_json` and `allocation_mode='exclusive'` with NULL
    `core_scheduling` are rejected (SQL three-valued logic would otherwise let
    an unknown CHECK pass). `exclusive` deliberately stores no host
    CPU ids, quarantine, or fingerprint because those are node-local and
    destination preflight resolves them from destination inventory; CP stores
    the portable semantic mode/topology/core-scheduling that destination
    rebuild must preserve. All columns are absent/NULL-preserving for
    pre-change rows; clearing placement deletes the row atomically; updates
    replace the row atomically. `ON DELETE CASCADE` plus atomic delete/replace
    on VM deletion/deleted-id reuse ensures a stale placement row cannot
    attach to a reused `vm_id`; raw-row dispatch resolution includes this
    table with the same tombstone/deleted-id rules as slice 2.
  - **Per-node CPU inventory tables** mirroring the
    `node_hugepage_inventory`/pools discipline:

    ```sql
    CREATE TABLE node_cpu_inventory (
        node_id TEXT PRIMARY KEY REFERENCES nodes(node_id) ON DELETE CASCADE,
        architecture TEXT NOT NULL,
        probed_unix_ms INTEGER NOT NULL CHECK (probed_unix_ms >= 0),
        status TEXT NOT NULL CHECK (status IN ('OK', 'PARTIAL', 'UNAVAILABLE')),
        detail TEXT,
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
    );

    CREATE TABLE node_cpu_topology (
        node_id TEXT NOT NULL REFERENCES node_cpu_inventory(node_id) ON DELETE CASCADE,
        host_cpu INTEGER NOT NULL CHECK (host_cpu >= 0),
        online INTEGER NOT NULL CHECK (online IN (0, 1)),
        isolated INTEGER NOT NULL CHECK (isolated IN (0, 1)),
        package_id INTEGER NOT NULL,
        die_id INTEGER,
        core_id INTEGER NOT NULL,
        smt_siblings_json TEXT NOT NULL CHECK (
            json_valid(smt_siblings_json)
            AND json_type(smt_siblings_json) = 'array'
            AND length(smt_siblings_json) <= 256
        ),
        PRIMARY KEY (node_id, host_cpu)
    );
    ```

    `node_cpu_topology` stores one row per **possible** CPU (so
    possible/online/offline/isolated sets are derivable); every persisted row
    (online or offline) has `package_id`, `core_id`, and the sorted unique
    `smt_siblings_json` array because probe `OK` requires topology facts for
    every possible CPU (§2.1); `die_id` is NULL only when unavailable.
    Accepted `OK` reports atomically delete+insert inventory and rows; absent,
    `PARTIAL`, `UNAVAILABLE`, malformed, withdrawn, or node-tombstone reports
    delete the inventory row (cascade removes rows), never fabricate facts.
    Freshness is the existing 45 s bound plus future-skew refusal.
  - Existing VMs whose explicit placement exists only in Core/legacy local
    state without a CP carrier must not have placement invented or dropped;
    CP update/migration remains fail-closed (`MIGRATION_UNSUPPORTED_CPU_PLACEMENT`
    or typed prerequisite refusal) until reconciled with explicit operator
    input. `build_core_destination_definition` must select the
    `vm_cpu_placement` row, reconstruct `topology`/`core_scheduling` and
    `mode`/explicit `affinity`, and require destination preflight to resolve
    destination `assignments`/quarantine/fingerprint before writing the
    preflight report/definition.

### 2.7 Migration re-pin and snapshot/restore normalization

- **Destination preflight re-pin.** Placement-bearing migration always
  requires the `cpu-allocation` capability to be advertised and enabled
  unconditionally on **both** source and destination nodes; absent, withdrawn,
  or gate-closed capability refuses terminal `MIGRATION_CPU_UNSUPPORTED`
  before journaling/writes. CP preflight and destination Core admission also
  require fresh `OK` CPU topology inventory on both nodes and matching
  portable semantics: vCPU/topology dimensions and product,
  `core_scheduling`, SMT isolation policy, and `allocation_mode`.
  Destination Core allocates and durably reserves the destination host CPU
  set plus quarantined siblings in its node-local serialized admission
  transaction and computes the destination `topology_fingerprint` before
  standby VMM materialization/journaling; refusal writes no staging, journals
  no migration/operation, leaves the source VM running and its allocation
  owned, and returns a typed terminal `MIGRATION_CPU_*` refusal.
  - `mode="explicit"`: exact host CPU ids per vCPU are part of request
    semantics. Destination must have those exact ids online, compatible, and
    available; mapping never changes ids. Missing/offline/unavailable or
    semantic mismatch refuses `MIGRATION_CPU_PLACEMENT_MISMATCH`; destination
    sibling/topology pairing must validate against fresh evidence.
  - `mode="exclusive"` (resolved `dedicated`): destination must preserve the
    resolved guest topology dimensions (`threads_per_core` 1 or 2,
    `cores_per_die`, `dies_per_package=1`, `packages=1`), sibling-pair
    layout, `core_scheduling = Vm`, and SMT-sibling isolation/quarantine
    semantics. It selects a destination host CPU set using the **constrained
    destination allocator in §2.5** over required topology from the CP
    carrier (not the initial-dedicated preference algorithm, and with no
    width fallback), excluding other owners' assigned/quarantined CPUs. It
    must refuse `MIGRATION_CPU_CAPACITY_EXHAUSTED` if the exact layout is
    unavailable and never silently downgrade to `standard` or reinterpret as
    explicit pinning. Source/destination mode/topology/core-scheduling
    divergence refuses `MIGRATION_CPU_PLACEMENT_MISMATCH`.
  Typed mismatch, missing inventory, unsupported capability, and
  conflict/capacity all fail closed; there is no silent fallback,
  re-interpretation, or dropping of placement fields. Cutover promotes the
  staging allocation without double counting; source releases only after
  durable source VMM-absence proof; pre-send cleanup releases only after
  durable proof no VMM was materialized. The existing
  `MIGRATION_UNSUPPORTED_CPU_PLACEMENT` refusal stays in place until this
  carrier/re-pin path is implemented, and no migration re-pin is claimed by
  this design.
- **Snapshot/restore normalization and mismatch.** The restore normalizer
  keeps the existing strict `cpus.affinity[]` key/type schema and its existing
  **null-vs-empty equivalence** (`normalize_cpu_affinity` already maps JSON
  `null` and `[]` to absent; this is preserved, not newly added). Slice 3 adds
  validation bounds/semantics for present mappings: exactly one host CPU per
  vCPU (`host_cpus.len() == 1`), vCPU coverage `0..vcpus-1`, duplicate/CPU-id
  bounds, topology/SMT pairing, and normalized comparison against the
  durable authorized placement. `ComputeSpec.allocation.mode` is not a
  Cloud Hypervisor payload field; it is read from the durable Core definition
  during restore admission (and from the CP carrier for migration rebuild),
  not stored in the restore marker or fabricated into snapshot config.
  Matching explicit values normalize equal; different affinity set, topology,
  `core_scheduling`, mode, missing/extra placement, or missing fingerprint
  entry fails closed before marker write or VMM call (existing
  `BOOT_SNAPSHOT_MISMATCH` for config integrity mismatch;
  `CPU_TOPOLOGY_CHANGED` for host topology/fingerprint drift; typed
  availability/admission refusal otherwise). Snapshot capture adds no
  allocation. Slice-3 same-VM restore preserves the exact durable allocation
  for **both** modes only after fresh topology-fingerprint, assigned-CPU
  online, quarantine-closure, and VMM-absence admission; restoring a
  placement-bearing snapshot to a different VM/node target refuses typed
  unsupported rather than re-pinning under either mode, and a restored host
  whose topology is unavailable/changed/CPU offline refuses typed rather than
  silently re-pinning or falling back. Restore marker schema need not change;
  admission revalidation happens before marker write/VMM call and unwinds
  through existing marker phases. `vm-config.json` persists exact CH-visible
  placement fields (`cpus.affinity`, `cpus.topology`, `cpus.core_scheduling`)
  atomically with readback/verification; clearing removes keys; running-VM
  changes refuse before config/VMM effects; stop/start/respawn reuse persisted
  values only after fresh admission and fingerprint validation.

### 2.8 Capability gate policy and qualification plan

- **Capability token policy.** Reserve exact token `cpu-allocation` for
  agents/CP that implement host CPU topology inventory, affinity validation,
  exclusive allocation admission, and pinning. It is **default-off and
  unadvertised until qualification** and is not added to any advertised
  capability list by this design. While absent or withdrawn:
  - CP refuses explicit affinity/`dedicated` create/update/placement and
    dispatch with `FEATURE_UNAVAILABLE` before desired-state mutation,
    journaling, or agent RPC; the node remains schedulable for unrelated
    `standard` work;
  - CP shared-migration preflight refuses `MIGRATION_CPU_UNSUPPORTED` before
    journaling;
  - legacy direct paths that cannot consult Core allocation state refuse typed
    `FEATURE_UNAVAILABLE` before persistence/VMM effects and advertise no
    token;
  - CP never sends affinity/dedicated fields to a non-advertising agent.
  Implementation may include an internal default-off support gate for
  automated tests, but production advertisement/enablement requires a
  separate maintainer decision with linked qualification evidence and a
  compatibility-matrix update.
- **Nested-KVM/host-thread qualification plan.** When slice 3 is implemented,
  record bounded live evidence in
  `docs/evidence/performance-profile-slice3-1256.md` from an exclusive
  isolated Linux `/dev/kvm` lab using production-default release binaries
  (no mocks/diagnostic flags/host workarounds), with exact commit, host
  kernel, binary/artifact hashes, commands, logs, and cleanup proof. Capture
  `lscpu`, `lscpu -e`, `/proc/cpuinfo`, `/proc/cmdline`, `/sys/devices/system/cpu/{online,possible,isolated}`,
  per-CPU topology/sibling files, `taskset -pc <ch-pid>`, `/proc/<ch-pid>/status`
  `Cpus_allowed_list`, persisted `vm-config.json`, CH `vm.info`/config, and
  guest topology evidence. Legs:
  1. topology/SMT inventory on the real host (SMT width, offline CPU
     exclusion, isolated CPU behavior, malformed/missing/withdrawn/stale
     inventory refusal, freshness recovery);
  2. explicit affinity valid/invalid matrices (coverage, duplicates, counts,
     unknown/offline CPU, topology product, SMT pairing, x86_64/aarch64
     limits, exact CH `cpus.affinity` payload bytes, absent-field bytes);
  3. exclusive ownership across create/stop/start/respawn/update/delete,
     unproven tombstone retention, live-update refusal, and proven cleanup
     release;
  4. concurrent/parallel create/start conflict and capacity serialization
     (exactly one VMM materializes; loser terminal typed refusal with no
     VMM/desired-state/journal side effect);
  5. SMT-sibling isolation proof: sibling host threads never allocated to a
     second VM; guest `threads_per_core=2` pinned to true host sibling pair;
     observed CH process affinity matches allocation;
  6. placement/admission pre-journal refusal and no-silent-fallback evidence,
     including capability-absent/withdrawn refusal and node remaining
     schedulable for `standard`;
  7. snapshot/restore preservation, mismatch refusal, topology-change/offline
     refusal, and same-VM/new-target ownership semantics;
  8. migration destination preflight re-pin/mismatch/conflict refusals for
     both `explicit` exact-id and `exclusive` equivalent-selection modes, and
     (only when independent second-node/shared-storage and `#1246` blockers
     are resolved) cross-node preservation/cutover evidence; otherwise record
     explicit refusal-only/non-qualification gaps;
  9. combined affinity + hugepage admission atomicity/refusal without partial
     allocation;
  10. dedicated profile resolution only after full-semantics implementation,
      still gated default-off, with explicit non-qualification until evidence
      and maintainer enablement.
  Passing automated tests alone is never qualification; any partial run
  records explicit gaps and `#1256` stays open.

## 3. Staged implementation slices (post-acceptance; not started)

The design gate is accepted by the 2026-12-29 maintainer decision. Slice 3 is
scheduled only with dedicated capacity that does not displace the P0/P1
qualification lanes (`#1246`, `#1208`, `#1213`, `#1203`, `#1253`), and no slice
starts until the CP migration slot is explicitly reserved per §5 of the Wave 9
plan at implementation time. The implementation may land in separate reviewed
PRs only if each intermediate state remains fail-closed and does not claim
partial capability. Slice 4 NUMA/zones is deferred until slice 3 is qualified
and `numa-aligned` remains refused/default-off.

| Stage | Scope | Key surfaces | Gate |
|---|---|---|---|
| 3a — model/contract/restore schema | `CpuAffinity` (exactly one host CPU), `CpuAllocationMode` (`explicit`/`exclusive`), `CpuAllocation` (`mode`, `assignments`, `quarantined_host_cpus`, `topology_fingerprint`), strict validation/coherence/SMT/dedicated-derivation rules, additive `ComputeSpec`/`VmSpec`/`VmConfig`/definition fields, absent-byte preservation, restore-normalizer bounds/compare hooks, additive proto field 22 and token constant defined but unadvertised | `chv-common`, `cellhv-core-types`, `chv-agent-core/spec`, `chv-hypervisor-api`, `chv-agent-runtime-ch/restore_marker`, `proto/controlplane/control-plane-node.proto` | model/absent bytes/restore/refusal tests; `dedicated` and affinity requests still typed unsupported/`FEATURE_UNAVAILABLE` until later stages |
| 3b — host inventory + CP persistence | strict agent CPU topology/SMT/offline/isolated probe, proto field 22 emission only under default-off gate, CP additive migration (`vm_cpu_placement`, `node_cpu_inventory`, `node_cpu_topology` exactly per §2.6; slot reserved only in the scheduled implementation PR, coordinated with `#974`) + inventory repository withdrawal/freshness | `chv-agent-core/inventory`, CP migration/`chv-controlplane-store`, `chv-controlplane-service/inventory`, proto generated by build | sysfs/proc parser, malformed/missing/withdrawal/freshness, migration immutability/pinning tests; no token advertisement |
| 3c — Core durable allocation/admission | durable `ComputeSpec.allocation` in Core definition (no Core migration), node-local serialized projection across all states/tombstones/staging, atomic `BEGIN IMMEDIATE` create/update/delete delta, mode semantics, non-live update contract, materialization/fingerprint revalidation, legacy direct refusal, read-only node preflight for CP | `cellhv-core-types`, `cellhv-core-store`, `cellhv-core-operations`, `chv-agent-runtime-ch/core_runtime`, `chv-agent-core/legacy_core_adapter`, agent RPC/preflight | projection/state/parallel/tombstone/rollback/update contract/mode/fingerprint/legacy refusal tests; no Core migration |
| 3d — runtime payload + persistence + restore | exact CH `cpus.affinity` emission only when configured, validation before HTTP, `vm-config.json` atomic persist/readback/clear and next-boot/live refusal, stop/start/respawn reuse after admission, restore admission before marker with durable mode/fingerprint checks | `chv-agent-runtime-ch/process`, `restore_marker`, `vm-config` paths | golden payload bytes, stop/start/respawn, restore mismatch/topology-change/offline tests |
| 3e — CP/BFF/placement/migration carriers | CP/BFF patching of new placement fields with tri-state validation, `vm_cpu_placement` persistence, placement fast-fail + node preflight refusal before journal/desired mutation, destination definition rebuild preserving `allocation_mode`/semantics and re-pinning using destination preflight, staging allocation/promotion/source release, complete `MIGRATION_CPU_*` codes in migration contract/terminal classification | `chv-controlplane-store`, `chv-controlplane-service/{orchestrator,migration_core,migration_shared,migration,lifecycle}`, `chv-webui-bff`, `chv-live-migration-v1`, compatibility/contract docs | carrier/migration repository tests, BFF/CP tri-state and refusal-before-mutation tests, migration preflight/staging/cutover/rollback tests, terminal classification |
| 3f — dedicated resolution + capability/qualification gate | implement full `dedicated` resolution only after 3a–3e satisfy its semantics, wire default-off capability gate, run bounded nested-KVM lab qualification plan, record evidence and non-claims; token remains unadvertised pending maintainer enablement | `chv-common::hypervisor::resolve_cpu_placement`, profile boundaries, capability matrix/agent registration, `docs/evidence/performance-profile-slice3-1256.md` | full semantic tests + live lab evidence + independent review; no enablement, no slice-4 claim |

A later slice-3 implementation must append an ADR-055 slice-3 design amendment
and atomically update the affected contracts/specs (`cellhv-core-operation-model.md`,
`cellhv-core-journal-executor.md`, `chv-cluster-api-v1.md`,
`chv-live-migration-v1.md`, `chv-cluster-compatibility-matrix-v1.md`) with the
implemented behavior. No proto field/generated Rust, migration, or code is
changed by this gate.

## 4. Tests and validation gates

- **Automated model/contract tests:** strict serde unknown-key rejection;
  absent-byte compatibility (definition without `allocation` re-serializes
  byte-identically, including slice-1 `topology`/`core_scheduling`-only and
  `standard` definitions); `CpuAllocationMode` `explicit`/`exclusive`
  encoding and no persisted profile name; `CpuAllocation` exact fields,
  sorted assignments/quarantine/fingerprint entries; single-host-CPU
  cardinality (empty/multi-CPU masks refused); complete vCPU coverage,
  duplicate/out-of-range/bound checks, host CPU id limits, x86_64/aarch64
  topology and guest-sibling-pair mapping (including allocation-bearing
  `threads_per_core > 2` refused on aarch64 while slice-1 topology without
  allocation keeps historical behavior), quarantine closure/symmetry,
  fingerprint completeness and architecture; deterministic §2.5 dedicated
  derivation including both layout branches, other-owner exclusion, and
  inability refusal; constrained destination exclusive re-pin preserving
  required topology with no width fallback; mutual
  exclusion of profile vs explicit fields; `standard` clear behavior and
  update mode/tri-state semantics; `dedicated`/`numa-aligned` typed
  unsupported preservation until their gates; Core/legacy/CP/BFF parity.
- **Inventory tests:** sysfs/proc CPU-list and SMT parser malformed/missing/
  asymmetric/overlap cases; offline and isolated classification, including
  probe `OK` requiring topology facts for every offline possible CPU and
  offline-sibling fingerprint representation vs non-OK
  `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE` refusal when facts are unreadable;
  probe status, freshness/future skew, withdrawal on non-OK/absent, node
  tombstone cleanup, no fabricated facts; CP
  `node_cpu_inventory`/`node_cpu_topology` atomic replace/delete-cascade,
  CHECK constraints (including `NOT NULL` offline topology facts), repository
  and migration immutability/pinning tests.
- **Durable allocation/admission tests:** projection across every VM state and
  unproven/failed/in-flight/ambiguous/`InspectRequired` delete tombstone;
  proven cleanup/operator-destructive release; update atomic delta and live
  state refusals; parallel create/start serialization; sibling-quarantine
  conflict; fingerprint mismatch on restart/start/respawn/restore;
  explicit-mode exact-id and exclusive-mode destination re-pin/mismatch paths;
  no silent fallback; legacy direct refusal; combined hugepage+CPU atomic
  refusal without partial reservation; migration staging dedupe/promotion/
  source retention/rollback; restore same-VM exact preservation/new-target
  refusal/topology-change refusal; read-only preflight vs authoritative Core
  admission.
- **CP carrier/dispatch tests:** `vm_cpu_placement` row absent/clear/replace,
  exact JSON encoding and NULL-safe cross-column CHECKs including negative
  insert/update tests for `allocation_mode IS NULL` with non-null
  `affinity_json` and for `allocation_mode='exclusive'` with NULL
  `core_scheduling` (both must be rejected), `explicit` affinity present vs
  `exclusive` affinity NULL with topology/`Vm`, deleted-id reuse cannot inherit
  stale placement, `build_core_destination_definition` rebuilds mode/topology/
  core-scheduling/explicit affinity and destination preflight resolves
  assignments/quarantine/fingerprint for both explicit exact-id and exclusive
  constrained re-pin, capability-absent/withdrawn refusal.
- **Migration/refusal tests:** complete node→CP mapping for all codes in §2.4,
  destination preflight mismatch/inventory/capacity/capability/reservation
  refusals before journaling; terminal classification of every
  `MIGRATION_CPU_*` code (`MIGRATION_CPU_UNSUPPORTED`,
  `MIGRATION_CPU_INVENTORY_UNAVAILABLE`,
  `MIGRATION_CPU_CAPACITY_EXHAUSTED`,
  `MIGRATION_CPU_PLACEMENT_MISMATCH`,
  `MIGRATION_CPU_RESERVATION_UNSUPPORTED`) in contract and
  `TERMINAL_MIGRATION_REFUSALS`; no operation/migration row on refusal; source
  remains running/owned.
- **Repository gates when code lands:** targeted `cargo check`/`test`/
  `clippy -p <packages> --all-targets -- -D warnings` first, then
  `cargo nextest run --workspace --no-fail-fast`,
  `cargo test --workspace --doc`, workspace clippy/build, `cargo fmt --all`,
  proto regeneration with `buf` checks where available, new migration
  immutability/pinning/repository tests, and
  `python3 -B scripts/check-docs-links.py` / relevant docs checks. High-risk
  disclosure (CPU isolation/allocation, placement/refusal, scheduling
  authority) and independent read-only review to `NO FINDINGS` are mandatory;
  signed commits use `Refs #1256` only.
- **This design gate:** documentation/link checks and independent read-only
  review only; no Rust/proto/migration/evidence/issue/release change. The link
  checker's default targets (`README.md`, `docs/install`, release/install
  docs) do **not** include `docs/plans`; validate this document explicitly with
  `python3 -B scripts/check-docs-links.py docs/plans/2026-12-29-1256-slice3-cpu-allocation-design.md`.
  On the current branch the Wave 9 plan target is present only in unmerged
  PR `#1333`, so that one link cannot resolve until `#1333` lands and this
  branch is rebased; every other link in this document must resolve now, and
  the final PR must be rebased after `#1333` (and the separate L4a work)
  lands and show zero broken links.

## 5. Acceptance criteria

**Design gate acceptance (recorded 2026-12-29):** this document is accepted
with exact scope, fixed
decisions for inventory/validation/ownership/admission/profile/carriers/
migration/restore/capability, explicit CP migration decision (required; exact
schema pinned; no slot reserved), staged slices, tests/validation gates,
slice-2 gap recording, and explicit non-claims; all links resolve when checked
explicitly with `scripts/check-docs-links.py` on this document **after**
rebasing on merged PR `#1333` (the Wave 9 plan link is intentionally retained
and currently resolves only once `#1333` lands); all other links resolve on
the current branch; independent review reaches `NO FINDINGS`.

**Future slice-3 implementation acceptance (not satisfied by this document):**
slice 3 is scheduled only with dedicated capacity not displacing P0/P1
qualification; all stages 3a–3e implement the fixed semantics with focused
tests; the CP migration is additive, reviewed, coordinated with `#974`,
pinned, and reserved on the then-next free CP slot before coding (no Core
migration); `dedicated` resolution is enabled only after full semantics;
capability token remains default-off/unadvertised until qualification/enablement
decision; bounded nested-KVM/host-thread evidence is recorded with explicit
gaps; no silent fallback, overcommit, sibling sharing, unpinned acceptance, or
dropped placement; `#1256` stays open for deferred slice 4 (and any missing
slice-2 evidence).

## 6. Remaining slice-2 gaps and explicit non-claims

Slice 2 is **not fully qualified** and its recorded gaps remain in force (see
[`docs/evidence/performance-profile-slice2-1256.md`](../evidence/performance-profile-slice2-1256.md)):

- **1 GiB hugepage pool limitation:** runtime provisioning failed because the
  host could only provide order-10 buddy blocks, while a 1 GiB hugepage
  requires boot-time order-18 reservation; only 1 GiB model validation and
  absent-pool capacity refusal were proven. No 1 GiB allocation/payload/guest/
  snapshot/migration qualification is claimed.
- **Cross-node migration blocked:** cross-node hugepage/migration preservation
  remains blocked on `#1246` (VMM seccomp/migration-worker fix and
  requalification) plus an independent second node/shared-storage/TLS lab;
  same-node hugepage transfer is out of scope and the shared-host logical
  node is non-independent evidence.
- **Guest limitation:** the 128 MiB direct-kernel guest F panicked with
  `System is deadlocked on memory`; its controller admission/allocation/delete
  release was evidenced but guest health/login is not claimed.
- The bounded 2 MiB/snapshot-restore refusal requalification is recorded in
  slice-2 evidence. Wave 9 L4a immediate-projection work is a separate
  branch/PR that lands independently; this document records it only as a Wave
  9 sequencing prerequisite and neither implements nor claims it. Neither
  item makes full slice-2 qualification; slice-2 automated and bounded live
  coverage remain explicitly non-qualification.

**Explicit non-claims for this design gate:**

- Planning/design only: no production code, proto/generated Rust, migration,
  lockfile, historical migration/hash, capability advertisement/enablement,
  token enablement, UI/CLI, qualification/support-table entry, issue
  closure/state change, release branch/tag/status, or `docs/release/status.yaml`
  change.
- No host CPU pinning, `cpus.affinity`, exclusive CPU allocation, SMT-sibling
  isolation, host topology/SMT inventory, `dedicated` profile mapping, or
  scheduler placement behavior is implemented or claimed by this document.
- No NUMA topology, `memory.zones`, host NUMA binding, `numa-aligned` profile
  mapping (slice 4), or live CPU/memory hotplug/ADR-052 B4 live resize/reservation
  behavior is implemented or claimed.
- No migration re-pin, destination reservation, or placement-preserving
  migration behavior is implemented; slice-1 `MIGRATION_UNSUPPORTED_CPU_PLACEMENT`
  remains in force until implementation.
- No slice-2 full qualification, 1 GiB hugepage allocation, cross-node
  migration success, or guest F health claim; `hugepage-accounting` remains a
  fail-closed compatibility gate only.
- No performance, SMT security/side-channel, or host-thread qualification
  claim is made from this plan or from tests alone; `cpu-allocation` is not
  advertised or enabled.
- Release truth remains stable `v0.3.0`, candidate `v0.4.0-rc.23`, Stage C
  window open (earliest close 2027-01-08), `qualified: false`; `#1256` stays
  open.
