# #1256 Slice 2 Hugepages Design Gate (Docs-Only)

**Status:** Design gate complete (2026-12-27), docs-only. Implementation and
qualification remain open; [#1256](https://github.com/o3kio/chv/issues/1256)
stays open.

**Authority:** Amends
[`docs/specs/adr/055-vm-performance-profiles.md`](../specs/adr/055-vm-performance-profiles.md)
§9. This plan records the bounded execution scope, decisions, carrier
confirmation, and validation/evidence plan for the follow-up implementation.
It changes no Rust, proto, generated code, migration, package lock, or release
status.

## 1. Scope and current state

ADR-055 §6 already states the normative slice-2 rules: explicit
`memory.hugepage_size`, no profile inference, host support/capacity checks
before journaling or starting, durable reservations covering stopped/starting
and running VMs, typed fail-closed errors, and persistence/restore/migration
preservation. The current implementation has only:

- `HypervisorOverrides.memory_hugepages` and
  `HypervisorTuning.memory_hugepages` (`Option<bool>`, global default
  `DEFAULT_MEMORY_HUGEPAGES = false`), persisted in CP as
  `vms.hv_memory_hugepages` and `hypervisor_settings.memory_hugepages`;
- Cloud Hypervisor payload emission of `memory.hugepages` in
  `crates/chv-agent-runtime-ch/src/process.rs`;
- restore normalizer acceptance of `memory.hugepage_size` (u64 bytes,
  singular, power-of-two, requires `hugepages=true`) in
  `crates/chv-agent-runtime-ch/src/restore_marker.rs`;
- existing `memory_shared || memory_hugepages` acceptance in Core migration
  validation, CP shared-migration preflight, and restore semantic validation;
- no explicit durable hugepage-size policy, host hugepage inventory, or
  cross-VM durable reservation accounting.

This gate pins the missing design before any implementation. It does not
implement slice 2, enable `numa-aligned`/`dedicated`, or claim qualification.

## 2. Fixed decisions

### 2.1 Model and carriers

- Canonical field: `memory_hugepage_size_bytes: Option<u64>` on
  `chv_common::hypervisor::HypervisorOverrides` and
  `cellhv_core_types::HypervisorTuning`, using `#[serde(default,
  skip_serializing_if = "Option::is_none")]` so existing definitions
  serialize without new keys. `HypervisorTuning::KNOWN_FIELDS` includes
  `"memory_hugepage_size_bytes"`; legacy/Core parity fixtures pin it.
- Wire/API names: legacy/agent `hypervisor_overrides.memory_hugepage_size_bytes`;
  Core `hypervisor_tuning.memory_hugepage_size_bytes`; CP column
  `vms.hv_memory_hugepage_size_bytes`; Cloud Hypervisor v53 payload key
  `memory.hugepage_size` (singular, unsigned bytes), matching the existing
  restore normalizer. No string size syntax, plural `hugepages_size`, or CHV
  size suffix is accepted in the model.
- `chv-hypervisor-api::VmConfig` carries the value through its existing
  `hypervisor_overrides` field (same path as `memory_hugepages`); no duplicate
  VmConfig field is added. `tuning_to_legacy` and `tuning_from_legacy` map it
  1:1.
- Supported explicit values are exactly `2_097_152` (2 MiB) and
  `1_073_741_824` (1 GiB), both powers of two, with shared constants in
  `chv-common::hypervisor`. Any other value is `InvalidArgument` on the input
  field. `memory_bytes` must be a positive exact multiple of the size; pages =
  `memory_bytes / size`.
- Coherence: an explicit size requires effective `memory_hugepages=true`. The
  CP/boundary resolves per-VM `hv_memory_hugepages` else global
  `hypervisor_settings.memory_hugepages`; if true it records the durable
  per-VM value as explicit `true` alongside the size. A size with effective
  `false` is refused `InvalidArgument`. Core validation requires
  `memory_hugepages == Some(true)` when size is present. Clearing hugepages to
  false must clear size in the same update.
- Legacy absent-size compatibility: `memory_hugepages=true` with size absent
  keeps the exact historical payload (`memory.hugepages=true`, no
  `hugepage_size` key) and durable serialization, but node admission still
  accounts it at the host default hugepage size reported by the fresh probe;
  an unresolvable/unsupported default refuses `HUGE_PAGE_SIZE_UNSUPPORTED`.
  `memory_hugepages=false`/absent with size absent is unchanged and reserves
  nothing.
- Profiles never supply, infer, or clear the hugepage size. `standard` is
  unchanged; `dedicated` and `numa-aligned` stay refused in slice 2. Running
  VMs never change hugepage policy in place; stopped/next-boot updates may
  change size/hugepages coherently, with running changes refused typed
  unsupported before persistence or VMM mutation.
- CP/BFF create/update parity (`crates/chv-webui-bff/src/handlers/vms.rs`,
  `crates/chv-controlplane-service/src/orchestrator.rs`): omitted size
  preserves, integer replaces, explicit JSON `null` clears; validation runs
  before CP desired-state mutation. No global default size is added to
  `hypervisor_settings`/`hypervisor_profiles`.

### 2.2 Host inventory

- Agent probe (`crates/chv-agent-core/src/inventory.rs`) enumerates
  `/sys/kernel/mm/hugepages/hugepages-<N>kB/`, reading strict decimal
  `nr_hugepages`, `free_hugepages`, `resv_hugepages`, `surplus_hugepages`;
  directory presence proves kernel support even when `nr_hugepages=0`.
  Default size is `Hugepagesize` from `/proc/meminfo` (the default hstate used
  by CH v53 `MFD_HUGETLB` without a size flag), cross-checked against a
  reported pool; unknown is `0`. Partial/unreadable probes report a non-OK
  status and never fabricate pools.
- Additive proto in `proto/controlplane/control-plane-node.proto`:
  `NodeInventory.hugepage_inventory` as field **21** (after `migration_tls=20`)
  containing `repeated HugepagePool pools` (size bytes, total/free/reserved/
  surplus pages), `default_page_size_bytes`, `probed_unix_ms`, a probe status
  enum (`UNSPECIFIED`/`OK`/`PARTIAL`/`UNAVAILABLE`), and `detail`. Generated
  Rust is produced by the later workspace build, never hand-edited.
- `ServiceVersions.feature_capabilities` gains exact token
  `hugepage-accounting`, advertised by slice-2 agents. CP requires it for
  explicit-size create/update and every hugepage migration preflight; absence
  is a typed refusal so an old agent cannot silently ignore the new JSON key.
- CP persistence: confirmed additive migration
  `cmd/chv-controlplane/migrations/0114_vm_hugepages.sql` containing:
  - `ALTER TABLE vms ADD COLUMN hv_memory_hugepage_size_bytes INTEGER CHECK
    (hv_memory_hugepage_size_bytes IS NULL OR hv_memory_hugepage_size_bytes >
    0);`
  - `node_hugepage_inventory(node_id PRIMARY KEY REFERENCES nodes ON DELETE
    CASCADE, default_page_size_bytes, probed_unix_ms, status, detail,
    updated_at)`;
  - `node_hugepage_pools(node_id REFERENCES node_hugepage_inventory ON DELETE
    CASCADE, page_size_bytes, total_pages, free_pages, reserved_pages,
    surplus_pages, PRIMARY KEY(node_id, page_size_bytes))`.
- Store/repository mirrors `node_nfs_mounts` discipline: one ordered/atomic
  replace on accepted OK reports; absent field or non-OK status deletes the
  node's rows so stale facts are withdrawn; node tombstone deletes rows in the
  same transaction. Freshness uses the existing 45 s
  `INVENTORY_STALE_AFTER_SECONDS` bound and future-skew handling; stale,
  withdrawn, absent, or unavailable facts fail closed with
  `HUGE_PAGE_INVENTORY_UNAVAILABLE` on admission/preflight.
- CP uses persisted fresh facts for scheduling/preflight/operator visibility;
  the node's Core admission probes the host live and remains the authoritative
  atomic gate.

### 2.3 Durable reservation accounting (no Core migration)

- Reservation projection per node and page size is derived from existing
  durable Core rows, so **no Core SQLite migration is added**:
  - every non-deleted `vms` row definition with effective hugepage policy,
    regardless of Stopped/Created/Running/Paused/Failed state, owns its pages;
  - every `migration_destination_staging` row in `state='staged'` on the
    destination owns a standby reservation for its staged definition, counted
    once per VM/owner and never alongside a duplicate canonical owner row;
  - accepted create/update operations change the projection inside the same
    `CoreStore` `BEGIN IMMEDIATE` acceptance transaction that writes the
    definition/operation; rejected operations write nothing.
- State rules: Stopped VMs keep their reservation so they can restart;
  Starting/Restarting/Reconcile do not add a second reservation; delete
  releases only after the VMM/ownership proof shows pages are gone; snapshot
  capture adds none; same-VM restore reuses the existing reservation; a
  new/different restore target acquires its own. Migration source keeps its
  reservation; destination staging reserves before standby VMM creation; at
  cutover the staging reservation promotes to the same canonical owner without
  double-counting, and source releases only after terminal cleanup proves the
  source VMM is gone. A same-node transfer is two physical owners during
  transfer and collapses to one at cutover.
- Admission invariants, revalidated atomically in a node-local serialized
  critical section (fresh host probe plus Core `BEGIN IMMEDIATE`):
  - `sum(reserved_pages(size)) <= total_pages(size)`;
  - before materializing a VMM whose pages are not already held by a live
    VMM, `free_pages(size) >= pages_for_this_vm`.
  Parallel starts/creates/restores/standby-creates are serialized so only one
  can consume remaining capacity; CP preflight cannot replace the destination's
  atomic recheck. A legacy direct path that cannot consult Core reservation
  state refuses hugepages typed unsupported rather than bypassing accounting.
- Typed codes:
  - `InvalidArgument` on model field for non-power-of-two/unsupported size,
    bad alignment, or coherence violations;
  - `ChvError::Precondition { code, reason }`:
    `HUGE_PAGE_INVENTORY_UNAVAILABLE`, `HUGE_PAGE_SIZE_UNSUPPORTED`,
    `HUGE_PAGE_CAPACITY_EXHAUSTED` for node admission/start/restore/standby;
  - CP shared-migration preflight additions:
    `MIGRATION_HUGE_PAGE_UNSUPPORTED`, `MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED`,
    `MIGRATION_HUGE_PAGE_POLICY_MISMATCH`; destination pre-send node refusal
    maps to the corresponding `MIGRATION_HUGE_PAGE_*` operation code.

### 2.4 Runtime, restore, migration, and failure behavior

- `process.rs` emits `memory.hugepage_size` only when explicitly configured;
  absent fields keep byte-identical historical payloads. Validation runs
  before HTTP/CH calls. `vm-config.json` persists the exact payload fields;
  next-boot updates rewrite/readback/verify atomically and clear removes the
  key; stop/start/respawn reuse it under fresh admission.
- Restore normalizer keeps `memory.hugepage_size` bytes/singular/power-of-two
  rules, adds slice-2 supported-size/alignment checks and absence equivalence,
  and relies on strict normalized comparison so explicit vs absent or a
  different size fails closed. No restore-marker schema change is needed:
  reservation/admission revalidation happens before the restore marker write
  or VMM call and unwinds through existing marker phases.
- Migration preserves the existing `memory_shared || memory_hugepages`
  acceptance rule unchanged; hugepages policy (boolean + explicit size) must
  be identical in source desired/runtime persisted config and destination
  definition, with `MIGRATION_HUGE_PAGE_POLICY_MISMATCH` on divergence.
  Destination preflight requires fresh inventory, capability token, supported
  size, and capacity; refusal happens before journaling or before standby VMM
  mutation, cleaning staging and leaving the source running/reserved.
- Failure/unwind: model/CP validation refuses before desired-state mutation;
  Core admission refuses before journaling/VMM calls; post-accept pre-mutation
  failures tombstone/clean staging so reservations release; no silent
  normal-page fallback, no overcommit, no pool resizing by agent/CP.
  Operator visibility uses additive node inventory facts, VM readback, and
  refusal reasons carrying node, size, requested/required/reserved/total/free
  pages.
- Explicit non-claims: no live memory hotplug or balloon reclaim
  qualification, no NUMA binding/`memory.zones`/guest `numa[]`, no CPU
  pinning/affinity/SMT/dedicated allocation, no profile mapping, no slices 3/4,
  no release/qualification claim, and #1256 stays open.

## 3. Implementation scope for the follow-up (not changed here)

| Area | Expected files |
|---|---|
| Shared model/payload | `crates/chv-common/src/hypervisor.rs`, `crates/chv-hypervisor-api/src/lib.rs`, `crates/chv-agent-runtime-ch/src/process.rs` |
| Core/legacy model and parity | `crates/cellhv-core-types/src/lib.rs`, `crates/chv-agent-core/src/spec.rs`, `crates/chv-agent-core/src/legacy_core_adapter.rs` |
| Core admission, restore, migration | `crates/cellhv-core-store/src/lib.rs`, `crates/cellhv-core-operations/src/`, `crates/chv-agent-runtime-ch/src/core_runtime.rs`, `crates/chv-agent-runtime-ch/src/restore_marker.rs` |
| Host probe/capability | `crates/chv-agent-core/src/inventory.rs` |
| CP/Store/BFF carriers | `crates/chv-controlplane-service/src/{orchestrator,migration_core,migration_shared,inventory}.rs`, `crates/chv-controlplane-store/src/{hugepage_inventory.rs,nodes.rs,lib.rs}`, `crates/chv-webui-bff/src/handlers/vms.rs` |
| Contracts/generated | `proto/controlplane/control-plane-node.proto` (generated later), `cmd/chv-controlplane/migrations/0114_vm_hugepages.sql`, `crates/chv-errors/src/lib.rs`, later contract error-table update in `docs/specs/contracts/chv-live-migration-v1.md` |

No production Rust, proto, generated file, migration, lockfile, or changelog is
modified by this design commit.

## 4. Required tests and evidence plan

Automated tests (non-live): model coherence/absent-field bytes and Core/legacy/
CP/BFF parity; exact CH payload JSON; restore normalization/mismatch; sysfs and
`/proc/meminfo` parsing plus malformed/missing/withdrawal/freshness cases;
probe and reservation projection across Stopped/Created/Running/Paused/Failed,
parallel starts, delete/cleanup, snapshot/restore reuse, migration cutover
dedupe and pre-send rollback; typed refusals before journaling/VMM effects;
stop/start persistence; shared-memory migration interaction and capability
gating; CP migration `0114` repository tests.

Live nested-KVM qualification, if a host with provisioned 2 MiB/1 GiB
hugepage pools is available, records evidence in
`docs/evidence/performance-profile-slice2-1256.md` for: 2 MiB and 1 GiB exact
payload/allocation, insufficient-pool refusal, parallel-start reservation, stop/
start persistence/delete release, snapshot/restore preservation and mismatch
refusal, same/cross-host migration preservation and destination refusal, and
hugepages-only (`memory_shared=false`) migration evidence for the open
contract question. If no such host is available, the evidence file records
explicit non-claims and keeps #1256 open; never record a partial run as
qualified.

## 5. Open maintainer decisions

1. **Legacy boolean-only hugepages.** Confirm keeping `memory_hugepages=true`
   with absent `hugepage_size` byte-compatible while admitting it only through
   host-default-size accounting, versus requiring explicit size for new
   creates after a compatibility window.
2. **Hugepages-only migration equivalence.** Preserve existing
   `memory_shared || memory_hugepages` acceptance for slice 2, and decide
   whether to require `memory_shared=true` in addition until live evidence
   settles `chv-live-migration-v1` open question 1.
3. **Carrier confirmation.** Confirm the reserved CP migration slot
   `0114_vm_hugepages.sql` with `hv_memory_hugepage_size_bytes` and the
   `node_hugepage_*` inventory tables, proto field 21, and token
   `hugepage-accounting`. Any future Core reservation table would require an
   explicit Core migration slot beyond 0019 and is not assumed here.
