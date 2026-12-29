# #1256 Slice 3b CPU Allocation Host Inventory and CP Carrier Bounded Implementation Plan

**Status:** bounded implementation plan / planning deliverable (2026-12-29),
Wave 10 lane L11. **Planning and documentation only.** This document changes no
production code, proto/generated Rust, database migration, capability
advertisement/enablement, qualification claim, issue state, or release status.
[#1256](https://github.com/o3kio/chv/issues/1256) stays open, slices 3–4 remain
unimplemented, and slice 2 remains unqualified.

**Authority and accepted baseline:** the slice-3 design gate is accepted by the
2026-12-29 maintainer decision recorded in
[`2026-12-29-wave9-maintainer-decisions.md`](2026-12-29-wave9-maintainer-decisions.md)
§3.6 and pinned in
[`2026-12-29-1256-slice3-cpu-allocation-design.md`](2026-12-29-1256-slice3-cpu-allocation-design.md).
This plan derives slice 3b from that accepted design without changing its
fixed semantics. It does **not** authorize implementation start: slice 3 is
scheduled only with dedicated capacity that does not displace P0/P1
qualification lanes (`#1246`, `#1208`, `#1213`, `#1203`, `#1253`), and this
plan itself takes or reserves no migration slot.

**Baseline:** `origin/main@e7def497`. Current migration heads are Core
`0020_iso_media_boot_order_operations.sql` and CP
`0116_vm_iso_media_boot_order.sql`. At implementation time, CP slot `0117` is
expected to be claimed first by `#1350` (node enrollment); slice 3b must
therefore re-read the then-current CP head and take the then-next free additive
CP slot — likely `0118` if `#1350` has landed as expected — after coordinating
and ordering with `#974`'s approved additive CP migration. **No concrete slot
is reserved by this document.**

Release truth is unchanged: stable `v0.3.0`, candidate `v0.4.0-rc.23`, Stage C
window open (earliest close 2027-01-08), `qualified: false`; see
[`docs/release/status.yaml`](../release/status.yaml).

**References:**

- [ADR-055 VM performance profiles](../specs/adr/055-vm-performance-profiles.md)
  §4–§5 and §8;
- [slice-3 design gate](2026-12-29-1256-slice3-cpu-allocation-design.md);
- [Wave 9 open-issue analysis and next-phase plan](2026-12-29-wave9-open-issue-analysis-and-next-phase-plan.md)
  §5 (migration reservations) and §9 Lane L4b;
- [slice-2 hugepages design](2026-12-27-1256-hugepages-slice2-design.md) and
  [slice-2 live evidence](../evidence/performance-profile-slice2-1256.md);
- [ADR-052 live CPU/memory hotplug reservations](../specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md);
- [live migration contract](../specs/contracts/chv-live-migration-v1.md),
  [cluster API contract](../specs/contracts/chv-cluster-api-v1.md),
  [compatibility matrix](../specs/contracts/chv-cluster-compatibility-matrix-v1.md),
  [Core operation model](../specs/cellhv-core-operation-model.md), and
  [Core journal executor](../specs/cellhv-core-journal-executor.md);
- [Phase D migration/re-home plan](2026-12-24-day2-phase-d-migration-rehome-plan.md)
  (migration table to update when a slot is actually used).

## 1. Scope, outcome, and stage boundaries

### 1.1 Slice 3b outcome (bounded implementation scope)

Slice 3b implements only the host-evidence and CP-persistence layer of the
accepted slice-3 design:

1. **Agent host CPU topology/SMT/offline/isolated probe and strict parsers.**
   Probe at enrollment and on every inventory cycle from
   `/sys/devices/system/cpu/{possible,online,present,isolated}`, per-CPU
   `online`, `topology/{thread_siblings_list|thread_siblings,core_id,physical_package_id,die_id}`,
   and `/proc/cmdline` (`isolcpus=`, with `nohz_full=`/`rcu_nocbs=` as
   supplementary isolation evidence), plus the existing architecture source.
2. **Additive proto contract emission behind an internal default-off gate.**
   `NodeInventory.cpu_topology_inventory` at additive field **22**, carrying
   probe status (`UNSPECIFIED`/`OK`/`PARTIAL`/`UNAVAILABLE`), architecture,
   `probed_unix_ms`, `detail`, possible/online/offline/isolated CPU-id
   collections, and bounded per-logical-CPU records for every possible CPU
   with CPU id, online, isolated, package/die/core ids (`die` absent when not
   exposed), and canonical sorted SMT sibling CPU ids. Generated Rust is
   produced only by the later workspace build and is never hand-edited. The
   reserved `cpu-allocation` token constant exists only as defined but
   **unadvertised**.
3. **One additive CP carrier migration** (no Core migration) creating exactly
   `vm_cpu_placement`, `node_cpu_inventory`, and `node_cpu_topology` with the
   pinned schema and NULL-safe CHECKs in §3.2.
4. **CP store repositories and inventory-service integration** mirroring the
   slice-2 hugepage inventory discipline: atomic replace for an accepted `OK`
   report; delete/withdraw (cascade to topology rows) for absent, malformed,
   `PARTIAL`, `UNAVAILABLE`, or withdrawn reports; node-tombstone cleanup;
   45 s freshness bound with future-skew refusal; strict validation of
   reported CPU facts before persistence. Placement-row store behavior and
   direct schema/NULL-safe CHECK tests land here; create/update acceptance,
   placement enforcement, and migration rebuild consume it in stage 3e.
5. **Migration immutability, pinning, and additive-upgrade tests**, migration
   table/phase-D table updates, and affected compatibility/contract spec
   updates for the implemented carrier/inventory behavior only.

### 1.2 Relationship to other slice-3 stages (not implemented here)

Slice 3 remains staged exactly as accepted in the design gate. This plan does
not widen 3b into adjacent stages:

| Stage | Owned behavior (outside 3b unless noted) | 3b handoff |
|---|---|---|
| 3a — model/contract/restore schema | `CpuAffinity`, `CpuAllocationMode`, `CpuAllocation`, `CpuTopologyFingerprint`, strict validation/SMT/dedicated derivation rules, additive `ComputeSpec`/`VmSpec`/`VmConfig` fields, absent-byte compatibility, restore-normalizer bounds, additive proto field 22 and token constant defined but unadvertised | 3b consumes 3a's additive model/proto definitions; if 3a has not landed, the scheduled 3b PR may carry only the additive field/enum/constant definitions it needs, still unadvertised and with no affinity/dedicated acceptance |
| 3b — this plan | strict agent probe/parser, default-off proto field emission, CP additive migration and inventory/placement schema, CP inventory repository withdrawal/freshness, immutable migration pinning | No create/update acceptance, no CH payload emission, no durable Core ownership/admission, no capability advertisement |
| 3c — Core durable allocation/admission | durable `ComputeSpec.allocation` in Core `definition_json`, node-local serialized projection across all states/tombstones/staging, atomic create/update/delete delta, fingerprint revalidation, read-only node preflight, legacy direct refusal | Later consumes 3b inventory facts; no Core migration |
| 3d — runtime payload/persistence/restore | exact CH `cpus.affinity[]` emission only when configured, `vm-config.json` atomic persist/readback/clear, stop/start/respawn reuse after admission, restore admission before marker | Requires fresh `OK` inventory and fingerprints from 3b |
| 3e — CP/BFF/placement/migration carriers | CP/BFF tri-state placement editing, `vm_cpu_placement` row write/replace/delete and dispatch, placement fast-fail + read-only node preflight before journal/desired mutation, destination definition rebuild/re-pin, staging promotion/source release, complete `MIGRATION_CPU_*` terminal classifications | Consumes 3b tables/repository/read APIs; migration preflight re-pin and refusal semantics remain governed by §4 |
| 3f — dedicated resolution + capability/qualification gate | full `dedicated` resolution only after 3a–3e satisfy semantics, default-off capability gate wiring, bounded nested-KVM/host-thread qualification evidence, non-claims | `dedicated` and explicit affinity requests stay typed unsupported/`FEATURE_UNAVAILABLE` until this gate; token stays unadvertised |

### 1.3 Current truthful facts that bound 3b

- `NodeInventory` currently ends at `hugepage_inventory = 21`
  (`proto/controlplane/control-plane-node.proto`); it has only aggregate
  `cpu_threads` and no per-CPU/SMT/offline/isolated facts. CP
  `node_inventory` has only aggregate `cpu_count` and no per-CPU rows.
- Slice-2 `HugepageInventoryRepository` and the inventory service's
  `replace`/withdrawal handling (`crates/chv-controlplane-store/src/hugepage_inventory.rs`,
  `crates/chv-controlplane-service/src/inventory.rs`) are the persistence
  pattern to mirror for strict probe validation, atomic replacement, and
  deletion on non-`OK`/absent reports.
- CP has no `topology`, `core_scheduling`, or `affinity` desired-state carrier
  beyond scalar `vm_desired_state.cpu_count`/`memory_bytes` and `vms` tuning
  columns; `placement_decisions` JSON is audit evidence and must not be
  promoted into desired-state authority.
- Core `vms.definition_json` already carries `VmDefinition`; the future
  additive `ComputeSpec.allocation` field suffices for durable ownership, so
  no Core migration is planned. Slice-1 `MIGRATION_UNSUPPORTED_CPU_PLACEMENT`
  remains in force until stage 3e implements carrier/re-pin migration.
- There is no `cpu-allocation` feature advertisement, no host CPU allocation
  ownership, and no host pinning behavior.

### 1.4 Explicitly out of scope

Stages 3a and 3c–3f behavior beyond the additive definitions needed by 3b;
any production acceptance of `cpus.affinity` or `dedicated`; Cloud Hypervisor
payload/`vm-config.json` emission; Core durable projection/admission and
legacy direct refusal; CP/BFF placement/update/dispatch and destination
preflight; migration re-pin implementation; capability advertisement or
enablement; slice-4 NUMA/zones and `numa-aligned`; ADR-052 live CPU/memory
hotplug; any migration slot reservation; any qualification/evidence claim.

## 2. Fixed invariants and fail-closed rules

1. **No capability enablement.** The exact token `cpu-allocation` is defined
   only as an unadvertised constant in 3b. No node advertises it, no CP accepts
   affinity/dedicated placement, no agent emits CH `cpus.affinity`, and no
   existing `standard` or slice-1 topology/core-scheduling request changes
   validation, payload bytes, or behavior. No operator-facing enablement flag
   is added; implementation may use an internal default-off gate for
   automated tests only.
2. **No fabricated topology.** A probe is `OK` only when every possible CPU
   (online **and** offline) has readable `physical_package_id`, `core_id`, and
   a symmetric SMT sibling set (every sibling lists back; sibling ids are
   possible CPUs), with `die_id` absent/null only where sysfs does not expose
   it, and facts that do not contradict sibling grouping. Missing, unreadable,
   malformed, overlapping, asymmetric, or internally inconsistent facts for
   any possible CPU produce `PARTIAL` or `UNAVAILABLE` with detail; never
   fabricated or inferred. Online state comes from the `online` list only
   (never inferred from topology files); `cpu0` without an `online` file is
   derived from the online list.
3. **Strict bounded parsing.** CPU lists accept only canonical
   comma-separated ranges/ids, expand to sorted unique `u32` CPU ids, and must
   fit the bounded inventory message. Every online/offline/isolated CPU must
   be within `possible`; isolated evidence from `/proc/cmdline` is
   cross-checked against sysfs `isolated` when present. Bounded limits apply
   to arrays and message size so hostile reports cannot exhaust memory.
4. **Availability and isolation policy.** Only online CPUs are allocatable.
   Offline, absent, or possible-but-not-online CPUs are excluded from
   automatic allocation and refused when explicitly named. Isolated CPUs
   (`isolated`/`isolcpus`) are never chosen automatically; explicit naming is
   permitted only in later stages when full topology/sibling evidence is `OK`,
   and remains exclusively owned. A later offline/topology change never
   triggers silent re-pin or fallback.
5. **Withdrawal is authoritative.** Accepted `OK` reports atomically
   delete+insert the inventory row and all topology rows; absent, malformed,
   `PARTIAL`, `UNAVAILABLE`, withdrawn, or node-tombstone reports delete the
   inventory row (cascade removes topology rows) and never leave stale facts.
   Freshness is the existing 45 s bound with future-skew refusal; stale,
   future-skewed, withdrawn, `PARTIAL`, or `UNAVAILABLE` evidence fails closed
   as `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE` for every future consumer.
6. **CP carrier fidelity.** `vm_cpu_placement` stores portable semantics only
   (`topology_json`, `core_scheduling`, `allocation_mode`, explicit sorted
   `affinity_json`); `exclusive` stores no host CPU ids, quarantine, or
   fingerprint because those are node-local. Absent row means no placement;
   clearing placement deletes the row atomically; updates replace atomically;
   `ON DELETE CASCADE` and atomic delete/replace on deletion/deleted-id reuse
   prevent stale placement attaching to a reused `vm_id`. No profile name is
   ever persisted.
7. **No Core migration, no historical migration edits.** Core uses the future
   JSON carrier only. The CP migration is additive, immutable once merged,
   pinned in `tests/fixtures/immutable-migrations.sha256`, and must not modify
   any historical migration or pinned hash. No backfill rewrites existing
   rows; absent pre-change rows remain semantically absent.
8. **No silent fallback or partial acceptance.** Any placement-bearing
   operation whose inventory, affinity ids, SMT policy, topology, or
   `dedicated` semantics cannot be satisfied is refused with a typed error;
   it is never downgraded to `standard`, stripped of placement fields, moved
   to an ineligible node, or accepted then left unpinned. Combined CPU +
   hugepage admission in later stages must reserve both or neither.
9. **Rollback-safe additive surface.** Older CP/agents ignore additive field 22
   and unknown tables; newer CP with an older/non-reporting agent sees absent
   inventory and fails closed, never invents facts. Since 3b enables no
   placement acceptance, rollback cannot strand host CPU ownership; later
   stages must preserve fail-closed behavior rather than silently dropping
   placement.

## 3. Data contracts and additive CP migration

### 3.1 Proto additive contract (field 22, default-off emission)

`NodeInventory.cpu_topology_inventory` uses additive field **22** after
`hugepage_inventory = 21`. Its content is exactly the accepted design envelope:

- probe status enum (`UNSPECIFIED`, `OK`, `PARTIAL`, `UNAVAILABLE`),
  `architecture`, `probed_unix_ms`, `detail`;
- canonical sorted unique CPU-id collections for `possible`, `online`,
  `offline`, and `isolated` CPUs;
- bounded per-logical-CPU records for **every possible CPU** with `cpu_id`,
  `online`, `isolated`, `package_id`, `core_id`, optional/absent `die_id`, and
  sorted unique `smt_siblings` CPU ids including self (or an equivalent
  canonical sibling-group encoding preserving these facts).

Probe `OK` requires package/core/SMT facts for offline possible CPUs as well
as online ones. The agent emits field 22 only when the internal default-off
slice-3 gate is enabled; production default configuration emits the field
absent and advertises no token. Older control planes ignore the field; an
agent that cannot provide `OK` evidence reports `PARTIAL`/`UNAVAILABLE` with
detail and never emits fabricated records.

### 3.2 CP additive migration (slot taken only at implementation time)

At implementation time the scheduled 3b PR must re-read the current CP
migration head, take the then-next free additive slot after coordinating and
ordering with `#1350` (expected `0117`, making `0118` likely) and `#974`
(approved additive CP migration, no slot reserved), update the migration table
in [the Phase D plan](2026-12-24-day2-phase-d-migration-rehome-plan.md) and
the Wave 9 migration-reservation table, and pin the new file's SHA-256 in
`tests/fixtures/immutable-migrations.sha256`. No historical migration or pin
is edited. The migration is additive only and creates exactly these tables
(exact accepted schema):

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

`topology_json` is the exact strict `CpuTopology` object; `core_scheduling` is
the exact PascalCase enum; `affinity_json` is the sorted exact
`Vec<CpuAffinity>` mapping and is present only for
`allocation_mode='explicit'`. The cross-column predicate is NULL-safe via
`CASE` and explicit null checks so `allocation_mode IS NULL` with non-null
`affinity_json` and `allocation_mode='exclusive'` with NULL
`core_scheduling`/`topology_json`/wrong scheduling are rejected. Every
persisted `node_cpu_topology` row (online or offline) has `package_id`,
`core_id`, and sorted unique `smt_siblings_json`; `die_id` is NULL only when
the host does not expose it. Accepted `OK` reports atomically delete+insert
inventory and rows; non-`OK`/absent/malformed/withdrawn/tombstone reports
delete the inventory row and cascade topology rows.

### 3.3 Store and inventory-service behavior (3b)

- **CPU topology repository:** mirrors slice-2 `HugepageInventoryRepository`
  discipline with explicit Parser/Validation types for probe status and
  canonical CPU facts. `replace` accepts only validated `OK` reports inside a
  transaction that deletes then inserts all rows; `delete` removes the
  inventory row and relies on cascade for topology rows; reads expose bounded
  per-node status/inventory/topology for later preflight and placement use
  without creating an authoritative cache. Freshness helper enforces the
  existing 45 s bound and rejects future skew.
- **Placement carrier repository/schema tests:** 3b creates the table and
  verifies exact JSON/CHECK behavior and lifecycle semantics directly in store
  tests (insert absent/clear/delete/replace, rejected negative rows, cascade,
  deleted-id reuse, tombstones). Full CP desired-state write/dispatch wiring
  is stage 3e; 3b must not start accepting placement fields in create/update.
- **Inventory service integration:** receives field 22 from
  `ReportNodeInventory`; validates architecture/sets/records and consistency
  (possible/online/offline/isolated partition and bounds, every record in
  possible, unique ids, sibling symmetry/closure, architecture match, finite
  sizes). Only a fully consistent `OK` report is persisted; absent or any
  other/malformed report deletes prior rows (withdraws) and persists no
  partial facts. Node deletion/tombstone path deletes inventory and cascades.
  No token is added to `ServiceVersions.feature_capabilities` or advertised
  capability lists.

## 4. Validation and typed refusal contracts

Slice 3b must make the accepted design's validation/refusal semantics
implementable and testable without prematurely enabling behavior. Its agent
and CP parser/store layers enforce inventory consistency and withdrawal; model,
admission, placement, lifecycle, migration, and restore refusals remain owned
by their stages but are pinned here as the governing contract.

### 4.1 Inventory and parser refusal semantics

- Any unreadable, missing, malformed, overlapping, asymmetric, inconsistent,
  or incomplete host CPU fact for any possible CPU produces `PARTIAL` or
  `UNAVAILABLE` with detail; CP withdraws prior inventory; consumers later
  refuse `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE`. There is no silent reduction to
  online CPUs.
- Any CP-reported `OK` containing inconsistent sets, duplicate/out-of-range
  ids, missing offline-CPU topology, asymmetric siblings, die/core/package
  contradiction, or oversized arrays is rejected and withdraws prior
  inventory; it is never partially stored.
- Missing, stale (>45 s), future-skewed, withdrawn, `PARTIAL`, or
  `UNAVAILABLE` topology evidence fails closed with
  `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE` for every create, update, placement,
  start, restore, standby, or migration operation that requests explicit
  affinity or `dedicated` (`compute.allocation` present). Existing slice-1
  topology/core-scheduling-only and `standard` VMs need neither the token nor
  CPU topology inventory and retain historical behavior and payload bytes.

### 4.2 Model/carrier validation contract (3a/3e; 3b supplies facts)

Exact `CpuAllocation` model fields (`mode` kebab-case `"explicit"`/`"exclusive"`,
sorted complete `assignments` covering `0..vcpus-1`, sorted unique
`quarantined_host_cpus`, `topology_fingerprint` with one sorted entry per
assigned/quarantined CPU and `architecture`; strict unknown-key rejection) and
absent-key compatibility are fixed by the design gate. Validation rules that
3b inventory must support and later stages must enforce:

- **CPU ids/counts/coverage:** every `CpuAffinity` has exactly one host CPU
  (`host_cpus.len() == 1`); empty, multi-CPU/cpuset masks, duplicate host CPU
  ids, out-of-range/unknown/offline CPUs, omitted/duplicate/out-of-range vCPU
  ids, and anything beyond `MAX_SUPPORTED_VCPUS` (8192 x86_64 Linux, 255
  elsewhere) are refused `InvalidArgument` at `compute.allocation.assignments`
  or typed availability refusal as designated below; never split or partially
  interpreted.
- **Topology/architecture:** existing slice-1 rules still apply (non-zero
  dimensions, exact product `== vcpus`, x86_64 `threads_per_core <= 2`,
  aarch64 `dies_per_package == 1`). Any allocation-bearing definition requires
  `threads_per_core` in `{1, 2}` on **all** architectures; allocation-bearing
  aarch64 `threads_per_core > 2` refuses `InvalidArgument` at
  `compute.topology` while slice-1 topology without allocation keeps its
  historical bound.
- **SMT policy and pairing:** when `threads_per_core == 2`, guest sibling
  pairs are `(2k, 2k+1)` and each must map to two distinct host sibling
  threads in the same physical core from fresh `smt_siblings` evidence; mapping
  to different cores, the same thread, or non-siblings refuses `InvalidArgument`
  at `cpus.affinity`. When `threads_per_core == 1` or topology is absent with
  explicit affinity, every SMT sibling of each assigned host CPU is
  quarantined and never assigned to another vCPU. Quarantine is the exact
  sibling closure minus assigned CPUs; cross-VM sharing of any assigned or
  quarantined CPU refuses `CPU_ALLOCATION_CONFLICT`. Fingerprint entries must
  be symmetric/closed and include offline quarantined siblings from `OK` probe
  facts or refuse unavailable inventory.
- **`core_scheduling`:** remains an independent explicit CH knob, never a
  substitute for pinning or SMT isolation. `mode="exclusive"` mandates
  `core_scheduling="Vm"` and a matching flattened topology (`packages=1`,
  `dies_per_package=1`, `threads_per_core` 1 or 2,
  `cores_per_die = vcpus / threads_per_core`); `mode="explicit"` permits absent
  topology (historical guest default) or any valid slice-1 topology. Named
  profiles are mutually exclusive with explicit `topology`, `core_scheduling`,
  or `affinity` (`InvalidArgument` before side effects).
- **Lifecycle/update:** placement updates are stopped/next-boot only; omitted
  placement preserves, explicit `affinity` replaces with `mode="explicit"`,
  full `dedicated` replaces with `mode="exclusive"`, `profile="standard"`
  clears topology/core_scheduling/allocation together, and `affinity: null`
  removes allocation while preserving separately persisted slice-1 fields.
  Clients cannot patch `mode` independently. Live/transient VMs refuse
  `CPU_AFFINITY_UPDATE_REQUIRES_STOPPED` before persistence/config/VMM
  mutation even when vcpus/memory are unchanged. A stopped `vcpus` change must
  preserve/replace coherent placement or clear it; never silently rewrite it.
- **`max_vcpus`/B4 reservations:** B4.1 is not implemented in the baseline.
  Until an approved B4 implementation defines the ceiling/affinity contract,
  any create/update combining affinity/dedicated placement with a reservation
  ceiling above boot `vcpus` refuses typed
  `CPU_AFFINITY_RESERVATION_UNSUPPORTED` (or `FEATURE_UNAVAILABLE` if the
  reservation field itself is unavailable) before persistence/VMM effects; no
  allocation is silently sized only to boot vCPUs. Live CPU hotplug remains
  unsupported/unadvertised.
- **`dedicated` profile:** remains the existing typed unsupported result until
  full semantics land in one reviewed implementation and the gate is enabled.
  Once implemented it resolves to `mode="exclusive"`, `core_scheduling="Vm"`,
  deterministic derived topology/assignments/quarantine/fingerprint per design
  gate §2.5 (prefer distinct physical cores; otherwise even vCPU SMT packing;
  otherwise `CPU_CAPACITY_EXHAUSTED`; no partial layout or `standard`
  fallback). `numa-aligned` remains refused/default-off in slice 3.

### 4.3 Node admission, placement, migration, and restore refusal contract

Exact codes are fixed by design gate §2.4 and must be added to error/contract
docs and tests when their owning stage lands (not in 3b):

| Condition | Model / Node/Core refusal | CP create/update/placement | CP migration preflight / destination admission |
|---|---|---|---|
| Malformed/partial/out-of-range/duplicate affinity, count/id bounds, incomplete coverage, topology product/SMT pairing mismatch | `InvalidArgument` on field | same before desired-state mutation | same `InvalidArgument` pre-validation before journaling |
| Topology inventory absent/stale/withdrawn/non-OK/malformed | `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE` | same before CP desired-state/journal/dispatch | `MIGRATION_CPU_INVENTORY_UNAVAILABLE` |
| Named CPU offline/unknown/unavailable for explicit ids | `CPU_AFFINITY_CPU_UNAVAILABLE` | same before mutation/journal | `MIGRATION_CPU_PLACEMENT_MISMATCH` |
| Host topology/architecture cannot realize requested guest topology/placement | `CPU_TOPOLOGY_UNSUPPORTED` | same before mutation/journal | `MIGRATION_CPU_UNSUPPORTED` |
| Exclusive CPU/sibling owned by another VM/staging | `CPU_ALLOCATION_CONFLICT` | same before mutation/journal | `MIGRATION_CPU_CAPACITY_EXHAUSTED` |
| Insufficient compatible online host CPUs/cores | `CPU_CAPACITY_EXHAUSTED` | same before mutation/journal | `MIGRATION_CPU_CAPACITY_EXHAUSTED` |
| Live-VM placement/affinity update | `CPU_AFFINITY_UPDATE_REQUIRES_STOPPED` | same precondition before desired-state mutation; Core revalidates | n/a |
| Allocated topology/CPU disappeared or changed after allocation | `CPU_TOPOLOGY_CHANGED` | propagated operation refusal before VMM materialization | `MIGRATION_CPU_PLACEMENT_MISMATCH` |
| Affinity/dedicated combined with unsupported reservation ceiling | `CPU_AFFINITY_RESERVATION_UNSUPPORTED` | same before mutation/journal | `MIGRATION_CPU_RESERVATION_UNSUPPORTED` |
| Node lacks/withdraws `cpu-allocation` token or legacy direct path | legacy/direct typed `FEATURE_UNAVAILABLE` | `FEATURE_UNAVAILABLE` before desired-state mutation/journal/agent RPC (terminal op, HTTP 501/gRPC `UNIMPLEMENTED`, node stays schedulable) | `MIGRATION_CPU_UNSUPPORTED` before journaling |
| Source/destination semantic divergence or explicit ids unavailable on destination | n/a | n/a | `MIGRATION_CPU_PLACEMENT_MISMATCH` |

The complete future `MIGRATION_CPU_*` refusal set is
`MIGRATION_CPU_UNSUPPORTED`, `MIGRATION_CPU_INVENTORY_UNAVAILABLE`,
`MIGRATION_CPU_CAPACITY_EXHAUSTED`, `MIGRATION_CPU_PLACEMENT_MISMATCH`, and
`MIGRATION_CPU_RESERVATION_UNSUPPORTED`; all five must be added to
[`chv-live-migration-v1.md`](../specs/contracts/chv-live-migration-v1.md) §5.1
and `TERMINAL_MIGRATION_REFUSALS` in
`crates/chv-controlplane-service/src/migration.rs` with terminal-classification
tests (membership and no retry-budget spend). Existing
`MIGRATION_UNSUPPORTED_CPU_PLACEMENT` stays in force until stage 3e replaces
the refusal path; later code must not emit it as a fallback descriptor.

**Future migration/restore semantics pinned by this plan (not implemented in
3b):** placement-bearing migration requires advertised/enabled
`cpu-allocation` on both source and destination, fresh `OK` topology on both,
and matching portable semantics (`mode`, topology, `core_scheduling`, SMT
policy). Destination Core reserves the destination CPU set and quarantined
siblings in its serialized admission transaction and computes the destination
fingerprint before staging materialization/journaling; refusal writes no
staging, journals no operation, leaves the source running/owned, and returns a
typed terminal `MIGRATION_CPU_*` code. `explicit` preserves exact host CPU ids
(no remapping); `exclusive` runs the constrained destination allocator for the
required exact topology with no width fallback and refuses
`MIGRATION_CPU_CAPACITY_EXHAUSTED` if unavailable. Neither mode downgrades to
`standard` or loses its mode. Snapshot restore preserves exact durable
allocation on the owning node without re-pinning for both modes; normalized
snapshot `cpus.affinity[]` must equal durable assignments, topology/
core-scheduling must match normalized rules, fresh probe must match fingerprint
and online/quarantine closure; mismatch refuses before marker write/VMM call
(`BOOT_SNAPSHOT_MISMATCH`, `CPU_TOPOLOGY_CHANGED`, or typed
availability/admission). New-VM/node restore target for a placement-bearing
snapshot refuses typed unsupported rather than re-pinning. `mode` is read from
the durable Core definition/CP carrier, never stored in the restore marker or
CH snapshot config.

## 5. Work breakdown and sequencing (bounded implementation units)

Recommended reviewable units once scheduled and accepted; each must leave the
system fail-closed and unadvertised:

1. **Agent probe/parser + unit tests** (`chv-agent-core/src/inventory.rs` and
   bounded parser module/tests): sysfs/proc collection, strict CPU-list
   expansion, offline/isolated classification, all-possible-CPU topology/SMT
   validation, `PARTIAL`/`UNAVAILABLE` detail, bounded sizes.
2. **Proto additive field 22 + default-off emission + generated build**
   (`proto/controlplane/control-plane-node.proto`, generated Rust via build
   only, agent inventory construction behind internal default-off gate, token
   constant defined but unadvertised). Depends on/aligns with 3a additive
   definitions; no CH payload changes.
3. **CP additive migration + immutability pin + store repository tests**
   (slot taken then-next at implementation time, coordinated with `#1350`/
   `#974`; schema exactly §3.2; negative CHECK tests, additive upgrade test,
   pin in `tests/fixtures/immutable-migrations.sha256`; update migration
   tables).
4. **CP CPU inventory repository + inventory-service withdrawal/freshness**
   (`crates/chv-controlplane-store/src`, `crates/chv-controlplane-service/src/inventory.rs`,
   mirroring hugepage handling): strict report validation, atomic replace,
   withdrawal on non-OK/absent/malformed, node tombstone cleanup, freshness
   helper, no capability advertisement.
5. **Placement carrier schema/repository boundary + contract doc updates**
   (`vm_cpu_placement` store semantics/tests as above; update implemented
   carrier/inventory specs and compatibility/contract docs truthfully; keep
   `MIGRATION_UNSUPPORTED_CPU_PLACEMENT` documented until 3e; no placement
   acceptance surface yet).

## 6. Rollback and fail-closed behavior

- **Rolling upgrade/rollback:** field 22 is additive; older CP ignores it and
  older agents omit it. New CP sees absent/non-OK evidence as
  `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE` for later placement consumers and
  never invents facts. Since 3b advertises no token and accepts no affinity/
  dedicated create/update, an old binary rollback cannot orphan or silently
  downgrade host CPU allocation. Additive tables may remain after binary
  rollback; they are ignored by old binaries and require no destructive down
  migration. Historical migrations and pinned hashes are never edited.
- **Runtime fail-closed:** any probe/validation/withdrawal/freshness failure
  removes eligibility and refuses later placement-bearing operations before
  journaling/VMM mutation. Operators can always fall back to `standard`
  behavior only by explicitly requesting a standard VM; the system never
  silently converts a placement-bearing request to `standard`.
- **Migration/restore safety (future stages):** refusal before journal/staging
  or marker/VMM call leaves source/VM unchanged; source allocation is released
  only after durable proof its VMM is absent; pre-VMM staging cleanup releases
  only after durable proof no VMM materialized.
- **Disable path:** the internal default-off gate stays off by default; if a
  defect is found after implementation, withdrawing/omitting inventory and
  keeping `cpu-allocation` unadvertised returns placement requests to typed
  refusal without affecting unrelated `standard`/slice-1 workloads.

## 7. High-risk disclosure and review requirements

This work touches high-risk surfaces under `CONTRIBUTING.md`: host CPU
isolation/scheduling authority and exclusive ownership; scheduler/placement
refusal and admission-before-journal semantics; migration staging/lifecycle
authority; database schema/migration/data-protection (additive carrier tables
and no historical edits); capability gating and compatibility. Every 3b
implementation PR must include explicit high-risk disclosure, exact scope,
linked validation evidence (automated test names/results, migration
immutability/pinning results, docs checks), rollback/fail-closed analysis,
compatibility impact (old CP/agent behavior and absent-byte preservation), and
explicit non-claims. An independent read-only review loop to `NO FINDINGS` is
mandatory. Commits are signed and use `Refs #1256` only — never a closing
keyword. No production behavior is enabled by 3b; later stages must disclose
their own high-risk surfaces.

## 8. Test and evidence plan

### 8.1 Slice 3b automated tests (to be added with implementation)

- **Agent parser/probe matrix:** canonical CPU-list parsing and expansion,
  duplicate/overlap/reversed/malformed/out-of-possible rejection; `cpu0`
  lists/online-list derivation; older `thread_siblings` fallback; `die_id`
  absent vs present; `isolcpus`/`nohz_full`/`rcu_nocbs` + sysfs `isolated`
  cross-check; offline/possible-but-not-online classification; probe `OK`
  requiring package/core/SMT facts for offline possible CPUs; missing,
  unreadable, asymmetric, contradictory, or non-symmetric sibling facts;
  architecture mismatch; bounded message/array limits; no panics.
- **Proto/gate tests:** field 22 additive round-trip; absent field when the
  default-off gate is disabled; old-agent/absent-field compatibility; token
  constant defined but absent from every advertised capability list.
- **CP migration/store tests:** additive upgrade from pre-migration fixture to
  the new head preserving existing rows; exact table/CHECK constraints with
  negative inserts (e.g. `allocation_mode IS NULL` with non-null
  `affinity_json`; `allocation_mode='exclusive'` with NULL `core_scheduling`,
  NULL/non-`Vm` scheduling, or non-null `affinity_json`; invalid/oversized
  JSON; duplicate `(node_id, host_cpu)`; bad online/isolated bits); atomic
  replace/delete-cascade; `PARTIAL`/`UNAVAILABLE`/absent/malformed withdrawal;
  node tombstone cleanup; deleted-id reuse cannot inherit `vm_cpu_placement`;
  `ON DELETE CASCADE`; freshness 45 s boundary and future-skew refusal; empty
  inventory detail handling; migration immutability/pinning tests
  (`tests/test_migrations_immutable.py`, `scripts/check-migrations-unique.sh`).
- **Inventory-service tests:** reject/malformed reports withdraw without
  partial inserts; accepted `OK` reports replace atomically; tombstoned node
  reports cannot repopulate inventory; no `cpu-allocation` advertisement; old
  `hugepage_inventory`/slice-1 behavior unchanged.
- **Later-stage coverage linked from this contract (not claimed by 3b):**
  model absent-byte/strict serde/SMT/dedicated/constrained re-pin tests (3a/
  3f); Core durable projection/admission/parallel/tombstone/update/legacy
  refusal tests (3c); runtime golden payload/`vm-config.json`/stop-start-
  respawn/restore tests (3d); CP/BFF carrier/tri-state/refusal-before-mutation/
  destination rebuild/migration classification tests (3e); full workspace
  `cargo nextest run --workspace --no-fail-fast`, `cargo test --workspace
  --doc`, workspace clippy/build, `cargo fmt --all` gates when code lands.

### 8.2 Nested-KVM/host-thread qualification plan (future evidence, not a 3b claim)

When full slice 3 is implemented and scheduled, record bounded live evidence in
`docs/evidence/performance-profile-slice3-1256.md` using an exclusive isolated
Linux `/dev/kvm` lab and production-default release binaries (no mocks,
diagnostic flags, or host workarounds), with exact commit, host kernel,
binary/artifact hashes, commands, logs, and cleanup proof. Capture `lscpu`,
`lscpu -e`, `/proc/cpuinfo`, `/proc/cmdline`,
`/sys/devices/system/cpu/{online,possible,isolated}`, per-CPU topology/sibling
files, `taskset -pc <ch-pid>`, `/proc/<ch-pid>/status` `Cpus_allowed_list`,
persisted `vm-config.json`, CH `vm.info`/config, and guest topology evidence.
Legs required by the accepted design:

1. topology/SMT inventory on the real host (SMT width, offline exclusion,
   isolated behavior, malformed/missing/withdrawn/stale refusal, freshness
   recovery);
2. explicit affinity valid/invalid matrices (coverage, duplicates, counts,
   unknown/offline CPU, topology product, SMT pairing, x86_64/aarch64 limits,
   exact CH payload bytes, absent-field bytes);
3. exclusive ownership across create/stop/start/respawn/update/delete,
   unproven tombstone retention, live-update refusal, proven cleanup release;
4. concurrent/parallel create/start conflict and capacity serialization
   (exactly one VMM materializes; loser terminal typed refusal with no
   VMM/desired-state/journal side effect);
5. SMT-sibling isolation proof (sibling never allocated to a second VM; guest
   `threads_per_core=2` pinned to true host sibling pair; observed CH process
   affinity matches allocation);
6. placement/admission pre-journal refusal and no-silent-fallback evidence,
   including capability-absent/withdrawn refusal and node remaining
   schedulable for `standard`;
7. snapshot/restore preservation, mismatch refusal, topology-change/offline
   refusal, and same-VM/new-target ownership semantics;
8. migration destination preflight re-pin/mismatch/conflict refusals for both
   `explicit` exact-id and `exclusive` equivalent-selection modes, and — only
   when independent second-node/shared-storage and `#1246` blockers resolve —
   cross-node preservation/cutover evidence; otherwise record explicit
   refusal-only/non-qualification gaps;
9. combined affinity + hugepage admission atomicity/refusal without partial
   allocation;
10. `dedicated` resolution only after full semantics, still gated default-off,
    with explicit non-qualification until evidence and separate maintainer
    enablement.

Passing automated tests is never qualification; any partial run records
explicit gaps and `#1256` stays open.

### 8.3 Documentation validation for this planning deliverable

```bash
python3 -B scripts/check-docs-links.py docs/plans/2026-12-29-wave10-1256-slice3b-cpu-allocation-implementation-plan.md
git diff --check
```

The default link checker targets do not include `docs/plans`, so this document
must be checked explicitly. On implementation PRs, also run the affected
targeted `cargo check`/`test`/`clippy -p <packages> --all-targets -- -D
warnings` first, then repository full gates and migration immutability/pinning
tests.

## 9. Explicit non-goals, gaps, and non-claims

- **Planning only:** no production code, proto/generated Rust, migration,
  lockfile, historical migration/hash, capability advertisement/enablement,
  token enablement, UI/CLI, qualification/support-table entry, issue state or
  release branch/tag/status, or `docs/release/status.yaml` change is made by
  this document. No migration slot is taken or reserved.
- **No slice-3 behavior implemented or claimed:** no host CPU pinning,
  `cpus.affinity` acceptance, exclusive allocation ownership/admission,
  SMT-sibling isolation, `dedicated` mapping, placement change, CH payload
  emission, `vm-config.json` persistence, migration re-pin, or restore
  normalization behavior exists in 3b. Slice-1
  `MIGRATION_UNSUPPORTED_CPU_PLACEMENT` remains in force.
- **No capability/qualification claim:** `cpu-allocation` stays default-off
  and unadvertised; no performance, SMT security/side-channel, or host-thread
  qualification is claimed from this plan, tests, or future partial runs.
- **Slice 4 deferred:** guest NUMA topology, `memory.zones`, host NUMA
  binding, `numa-aligned` profile mapping, 1 GiB NUMA alignment, and live
  CPU/memory hotplug/ADR-052 behavior are out of scope; `numa-aligned` remains
  refused/default-off.
- **Remaining slice-2 gaps stay explicit (slice 2 is not fully qualified):**
  1 GiB hugepage allocation/payload/guest/snapshot/migration qualification is
  blocked by host boot-time order-18 fragmentation (host runtime could only
  provide order-10 blocks; only validation and absent-pool refusal proven);
  cross-node migration remains blocked on `#1246` plus an independent
  second-node/shared-storage lab; the 128 MiB guest F panicked with `System is
  deadlocked on memory` (controller behavior evidenced, guest health/login
  not claimed); bounded 2 MiB evidence exists only as recorded in
  [`docs/evidence/performance-profile-slice2-1256.md`](../evidence/performance-profile-slice2-1256.md);
  `hugepage-accounting` remains a fail-closed compatibility gate only.
- Release truth remains stable `v0.3.0`, candidate `v0.4.0-rc.23`, Stage C
  window open (earliest close 2027-01-08), `qualified: false`; `#1256` stays
  open.

## 10. Acceptance gates

**This planning deliverable (satisfied by this document when reviewed):**
docs-only change; references the accepted design gate and 2026-12-29
maintainer decisions; records bounded 3b scope, invariants, exact carrier
schema, validation/refusal contracts, tests/evidence plan including
nested-KVM/host-thread evidence, high-risk disclosure, rollback/fail-closed
behavior, non-goals/non-claims, and explicit slice-2/slice-4 gaps; migration
slot language takes the then-next free CP slot after `#1350` (likely `0118`)
and coordinates with `#974` without reserving a slot; links and whitespace
checks pass; independent read-only review reaches `NO FINDINGS`.

**Future slice-3b implementation acceptance (not satisfied by this
document):** scheduled only with dedicated capacity not displacing P0/P1
qualification lanes; 3a prerequisites landed or fail-closed additive
definitions carried; CP additive migration taken on the then-next free slot
after coordinating/ordering with `#1350` and `#974`, updating migration tables
and pinning the immutable migration before use (no Core migration, no
historical edit); strict agent probe and CP persistence/withdrawal/freshness
semantics implemented and tested; proto field 22 additive and generated only;
`cpu-allocation` remains unadvertised/default-off and no affinity/dedicated
behavior is accepted; absent-byte and old CP/agent compatibility preserved;
high-risk disclosure with linked verification evidence and independent
read-only review to `NO FINDINGS`; targeted/full repository validation gates
pass; signed commits use `Refs #1256` only and keep `#1256` open.

**Future full slice-3 qualification (separate later decision):** stages
3a–3f implement all fixed semantics with their tests; `dedicated` resolves only
after full semantics and stays gated; destination preflight re-pin and typed
mismatch refusal work for both modes; snapshot/restore normalization/mismatch
parity holds; bounded nested-KVM/host-thread evidence records all legs with
explicit gaps; capability advertisement/enablement requires a separate
maintainer decision with linked qualification evidence and compatibility-matrix
update; no silent fallback, overcommit, sibling sharing, unpinned acceptance,
or dropped placement; slice 4 remains deferred and `#1256` stays open until
all adopted slices are proven.
