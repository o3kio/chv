# #1256 Slice 2 Hugepages Design Gate and Implementation Record

**Status:** Design gate complete (2026-12-27); slice-2 implementation landed
with non-live automated coverage only. Live nested-KVM qualification remains
open; [#1256](https://github.com/o3kio/chv/issues/1256) stays open and slice 2
is unqualified.

**Authority:** Amends
[`docs/specs/adr/055-vm-performance-profiles.md`](../specs/adr/055-vm-performance-profiles.md)
§6 and its appended 2026-12-27 “Slice 2 design gate amendment” (sections
A–E). This plan records the bounded execution scope, decisions, carrier
confirmation, and validation/evidence plan for the implementation, now
realized as recorded in §2 and §3 below. Non-claims and automated coverage are
recorded in
[`docs/evidence/performance-profile-slice2-1256.md`](../evidence/performance-profile-slice2-1256.md).
The original design gate added no Rust, proto, generated code, migration,
package lock, or release status; the follow-up implementation adds only the
slice-2 carriers and behavior described here.

## 1. Scope and current state

ADR-055 §6 already states the normative slice-2 rules: explicit
`memory.hugepage_size`, no profile inference, host support/capacity checks
before journaling or starting, durable reservations covering stopped/starting
and running VMs, typed fail-closed errors, and persistence/restore/migration
preservation. Before slice 2, the implementation had only:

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

This gate pinned the missing design before implementation. Slice 2 now
implements that design without enabling `numa-aligned`/`dedicated` or claiming
qualification.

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
  `chv-common::hypervisor`. The model validates only this fixed supported
  constant set, powers-of-two/alignment, and coherence; it does not inspect
  host architecture or hstate support. Any other value is `InvalidArgument` on
  the input field. `memory_bytes` must be a positive exact multiple of the
  size; pages = `memory_bytes / size`.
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
  missing, unknown, or unsupported host hstate/default refuses at node
  admission typed `HUGE_PAGE_SIZE_UNSUPPORTED`. `memory_hugepages=false`/absent
  with size absent is unchanged and reserves nothing.
- Profiles never supply, infer, or clear the hugepage size. `standard` is
  unchanged; `dedicated` and `numa-aligned` stay refused in slice 2.
- **Stopped/next-boot update contract change (implemented).**
  Before slice 2, Core `UpdateVm` and the legacy adapter rejected every
  `hypervisor_tuning` change. Slice 2 changed that contract atomically with
  reservation accounting: `UpdateVm` may change only the coherent
  hugepage pair (`memory_hugepages` and `memory_hugepage_size_bytes`) and only
  for a non-live VM whose observed state is `Created`, `Stopped`, or `Failed`
  with no live VMM ownership and no in-flight lifecycle, migration, restore,
  or snapshot operation. Every live-VMM state, including `Running` and
  `Paused`, plus `Unknown`/transient `Starting`/`Restarting`/`Reconcile`, is
  refused typed `HUGE_PAGE_UPDATE_REQUIRES_STOPPED`
  (`ChvError::Precondition`) before persistence or VMM mutation. All other
  hypervisor tuning fields remain immutable. Core acceptance writes the
  updated definition and the reservation delta in the same `BEGIN IMMEDIATE`
  transaction; the legacy adapter `reject_immutable_update_changes`, Core and
  legacy tests, and the affected docs (`cellhv-core-operation-model.md`,
  `cellhv-core-journal-executor.md`, `chv-cluster-api-v1.md`, and ADR-052)
  changed together with the implementation. The implemented contract is
  recorded in `cellhv-core-operation-model.md` §4 and
  `cellhv-core-journal-executor.md`.
- **CP/BFF create/update parity** (`crates/chv-webui-bff/src/handlers/vms.rs`,
  `crates/chv-controlplane-service/src/orchestrator.rs`): the persisted/domain
  field remains `Option<u64>`, but update decoding uses a boundary patch DTO
  with `Option<Option<u64>>` (or equivalent explicit raw-key presence and a
  present-nullable deserializer) because plain `Option<u64>` serde cannot
  distinguish omitted from JSON `null`. Omitted preserves, integer replaces,
  explicit JSON `null` clears; validation runs before CP desired-state
  mutation. On create absent/null means unset and an integer sets the size. No
  global default size is added to `hypervisor_settings`/`hypervisor_profiles`.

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
  `hugepage-accounting`, advertised by slice-2 agents. CP requires it for any
  create/update that requests effective `memory_hugepages=true` (with or
  without explicit size) and every hugepage migration preflight; absence is a
  typed fail-closed refusal so an old agent cannot silently ignore the new key
  or bypass accounting. Exact CP codes: create/update token absence is
  `FEATURE_UNAVAILABLE` (matrix §5: `Unimplemented`, gRPC `UNIMPLEMENTED`,
  HTTP 501, terminal for the operation, node remains schedulable for other
  work); shared-migration preflight token absence on source or destination is
  `MIGRATION_HUGE_PAGE_UNSUPPORTED` before journaling. The CP never sends
  explicit hugepage-size fields to a non-advertising agent. The token is
  advertised by slice-2 Core-managed/core-native agents only; explicit legacy
  authority advertises no token, and legacy direct apply/create paths refuse
  hugepage policy typed `FEATURE_UNAVAILABLE` before persistence/VMM effects.
  Slice 2 remains unqualified. CP create, the shared BFF `/v1/vms/metadata`
  route mounted in the CP admin router, and CP desired-state dispatch enforce
  the token for effective hugepages (including the global default), explicit
  size fields, and post-accept/post-BFF capability withdrawal before
  mutation/journaling/dispatch while leaving the node schedulable for other
  work.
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
- CP uses persisted fresh facts for scheduling, inventory-based migration
  fast-fail, and operator visibility; CP does not compute Core durable
  reservation projection and adds no node/Core preflight read endpoint in
  slice 2. The node's Core admission probes the host live and remains the
  authoritative atomic gate for durable reservation and free-page invariants.

### 2.3 Durable reservation accounting (no Core migration)

- Reservation projection per node and page size is derived from existing
  durable Core rows, so **no Core SQLite migration is added**:
  - every non-tombstoned `vms` row definition with effective hugepage policy,
    regardless of Stopped/Created/Starting/Running/Paused/Failed/restart/
    reconcile state, owns its pages;
  - every tombstoned/retained `vms` row whose runtime delete or VMM/page
    release is not proven — including failed, interrupted, retrying,
    in-flight, ambiguous, or `InspectRequired` deletes — continues to own its
    pages. Core sets `vms.deleted_at` at delete acceptance before runtime
    cleanup; that tombstone is retained runtime ownership, not proof of
    release. A reservation releases only on durable cleanup/VMM-absence proof:
    a successful terminal `DeleteVm` whose runtime cleanup proves the VMM and
    its pages are gone, or an operator-resolved destructive recovery proving
    the same. Unproven tombstones remain counted fail-closed until reconciled;
  - every `migration_destination_staging` row in `state='staged'` on the
    destination owns a standby reservation for its staged definition, counted
    once per VM/owner and never alongside a duplicate canonical owner row. A
    staging-owned tombstone releases only after a durable staging cleanup
    transition to cleaned that proves no VMM was materialized and no standby
    reservation remains (pre-send failure cleanup); it never releases merely
    because a tombstone row exists;
  - accepted create/update/delete operations change the projection inside the
    same `CoreStore` `BEGIN IMMEDIATE` acceptance transaction that writes the
    definition/operation; a hugepage tuning update writes the definition and
    reservation delta atomically, and rejected operations write nothing.
- State rules: Stopped VMs keep their reservation so they can restart;
  Starting/Restarting/Reconcile do not add a second reservation; delete
  acceptance retains the tombstone reservation and releases only after the
  VMM/page-release proof above; snapshot capture adds none; same-VM restore
  reuses the existing reservation; a new/different restore target acquires its
  own. Migration source keeps its reservation; destination staging reserves on
  the destination node before standby VMM creation; at cutover the staging
  reservation promotes to the same canonical owner on the destination without
  double-counting, and source releases only after terminal cleanup proves the
  source VMM and its hugepage pages are gone. Shared-storage migration
  requires `source_node_id != dest_node_id`
  (`chv-live-migration-v1` §3.1 rule 3). Same-node hugepage transfer is
  explicitly out of slice-2 scope: the shared path forbids same-node
  source/destination, and the legacy unix `local_precopy` path is not a
  reservation-aware hugepage transfer path and must fail closed for VMs with
  effective hugepage policy rather than transferring or duplicating pages
  without accounting. Slice 2 makes no same-host two-owner claim.
- Admission invariants, revalidated atomically in a node-local serialized
  critical section (fresh host probe plus Core `BEGIN IMMEDIATE`):
  - `sum(reserved_pages(size)) <= total_pages(size)`;
  - before materializing a new VMM whose pages are not already held by a
    runtime-proven live VMM, `free_pages(size) >= pages_for_this_vm`.
  Durable `observed_power_state` alone is never treated as proof of a live
  VMM owner: stale `Running`/`Paused` rows with dead/missing VMMs still
  require fresh free pages, while start/reboot/resume of a runtime-proven live
  VMM may reuse its existing allocation; create, migration destination, fresh
  restore, and dead-retry restore always require fresh free pages. Parallel
  starts/creates/restores/standby-creates are serialized so only one
  can consume remaining capacity; materialization paths revalidate with a
  fresh host probe and Core `BEGIN IMMEDIATE` inside that serialized node-local
  critical section and refuse `HUGE_PAGE_CAPACITY_EXHAUSTED` before VMM
  materialization. CP shared-migration preflight is limited to
  read-only inventory-based fast-fail using persisted fresh inventory facts
  (pool exists, supported size, policy match, and conservative host total/free
  check) because persisted `NodeInventory` does not contain the Core durable
  reservation projection; it never claims or substitutes for durable capacity
  proof. The destination node's Core admission remains authoritative for both
  durable-sum and free-page invariants. A legacy direct path that cannot
  consult Core reservation state refuses hugepages typed unsupported rather
  than bypassing accounting.
- Typed codes:
  - `InvalidArgument` on model field for non-power-of-two/unsupported fixed
    size constant, bad alignment, or coherence violations only; model
    validation does not inspect host architecture/hstate.
  - `ChvError::Precondition { code, reason }`:
    `HUGE_PAGE_INVENTORY_UNAVAILABLE` (inventory absent/stale/withdrawn/non-OK),
    `HUGE_PAGE_SIZE_UNSUPPORTED` (requested size or missing/unsupported host
    hstate/default at node admission), `HUGE_PAGE_CAPACITY_EXHAUSTED` for node
    admission/start/restore/standby, and `HUGE_PAGE_UPDATE_REQUIRES_STOPPED`
    for live-VM hugepage tuning updates.
  - CP shared-migration preflight additions:
    `MIGRATION_HUGE_PAGE_UNSUPPORTED`,
    `MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE`,
    `MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED`, and
    `MIGRATION_HUGE_PAGE_POLICY_MISMATCH`.
  - Complete node→CP refusal mapping:

    | Condition | Node/Core refusal | CP create/update | CP shared-migration preflight / destination admission |
    |---|---|---|---|
    | Model unsupported size, non-power-of-two, alignment, or coherence | `InvalidArgument` on field | same `InvalidArgument` before desired-state mutation | BFF/CP pre-validation same |
    | Hugepage tuning transition on live-VMM VM (including Paused) | `Precondition HUGE_PAGE_UPDATE_REQUIRES_STOPPED` | same precondition before desired-state mutation; Core revalidates | n/a |
    | Inventory absent, stale, withdrawn, or probe non-OK | `Precondition HUGE_PAGE_INVENTORY_UNAVAILABLE` | propagated as operation refusal (same code) before node journal/VMM side effect | `MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE` |
    | Requested size or host default hstate unsupported | `Precondition HUGE_PAGE_SIZE_UNSUPPORTED` | propagated (same code) before node journal/VMM side effect | `MIGRATION_HUGE_PAGE_UNSUPPORTED` |
    | Durable reservation sum or free-page admission exhausted | `Precondition HUGE_PAGE_CAPACITY_EXHAUSTED` | propagated (same code) before node journal/VMM side effect | `MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED` (inventory fast-fail or destination node admission mapping) |
    | Source/destination hugepage policy or size diverges | n/a | n/a | `MIGRATION_HUGE_PAGE_POLICY_MISMATCH` |
    | Node lacks `hugepage-accounting` token | CP refuses before dispatch | `FEATURE_UNAVAILABLE` before desired-state mutation/journaling (terminal op, node stays schedulable) | `MIGRATION_HUGE_PAGE_UNSUPPORTED` before journaling |

### 2.4 Runtime, restore, migration, and failure behavior

- `process.rs` emits `memory.hugepage_size` only when explicitly configured;
  absent fields keep byte-identical historical payloads. Validation runs
  before HTTP/CH calls. `vm-config.json` persists the exact payload fields;
  next-boot updates under the §2.1 non-live contract rewrite/readback/verify
  atomically and clear removes the key; live-VM states including Paused/
  Running are refused before config write or VMM mutation; stop/start/respawn
  reuse persisted values only under fresh admission.
- Restore normalizer keeps `memory.hugepage_size` bytes/singular/power-of-two
  rules, adds slice-2 supported-size/alignment checks and absence equivalence,
  and relies on strict normalized comparison so explicit vs absent or a
  different size fails closed. No restore-marker schema change is needed:
  reservation/admission revalidation happens before the restore marker write
  or VMM call and unwinds through existing marker phases.
- Migration preserves the existing `memory_shared || memory_hugepages`
  acceptance rule unchanged; hugepages policy (boolean + explicit size) must
  be identical in source desired/runtime persisted config and destination
  definition, with `MIGRATION_HUGE_PAGE_POLICY_MISMATCH` on divergence. Cross-
  node destination CP preflight requires the capability token on both nodes,
  fresh inventory, supported size, policy match, and inventory-based
  fast-fail capacity; refusal before journaling leaves the source running and
  reserved and writes no staging. The destination node Core admission is the
  authoritative durable-capacity gate and refuses before standby VMM
  materialization, cleaning staging/proven-no-VMM tombstone so reservations
  release only under the §2.3 release proof. Same-node hugepage transfer is
  out of scope as recorded in §2.3.
- Failure/unwind: model/CP validation refuses before desired-state mutation;
  Core admission refuses before journaling/VMM calls; post-accept pre-mutation
  staging failures release only after durable cleanup proves no VMM was
  materialized; VM delete/staging tombstones retain reservations until proven
  VMM/page release (§2.3); no silent normal-page fallback, no overcommit, no
  pool resizing by agent/CP. Operator visibility uses additive node inventory
  facts, VM readback, and refusal reasons carrying node, size,
  requested/required/reserved/total/free pages.
- Explicit non-claims: no same-node hugepage transfer or same-host two-owner
  claim; no live memory hotplug or balloon reclaim qualification; no NUMA
  binding/`memory.zones`/guest `numa[]`; no CPU pinning/affinity/SMT/dedicated
  allocation; no profile mapping; no slices 3/4; no release/qualification
  claim; and #1256 stays open.

## 3. Implementation scope (implemented)

The slice-2 implementation adds the carriers and behavior listed below, plus
the review-hardening boundaries: CP create/desired-state-dispatch capability
enforcement (dispatch resolves raw `vms` rows including succeeded-delete
tombstones and deleted-id reuse), shared BFF/CP metadata-route tri-state
validation and capability withdrawal handling, shared terminal
operation-status/migration-phase classification for in-flight update blocking
(including `Rejected`, `Conflict`, and `NeedsAttention`), typed legacy direct
hugepage refusal, and node-local serialized materialization-time admission
revalidation using actual live-VMM ownership evidence rather than durable
observed state.

| Area | Files |
|---|---|
| Shared model/payload and boundary tri-state | `crates/chv-common/src/hypervisor.rs`, `crates/chv-hypervisor-api/src/lib.rs`, `crates/chv-agent-runtime-ch/src/process.rs`, `crates/chv-agent-core/src/spec.rs` |
| Core/legacy model, update contract, and parity | `crates/cellhv-core-types/src/lib.rs`, `crates/chv-agent-core/src/legacy_core_adapter.rs`, `crates/cellhv-core-operations/src/lib.rs` |
| Core admission, reservation projection, restore, migration | `crates/cellhv-core-store/src/lib.rs`, `crates/cellhv-core-operations/src/`, `crates/chv-agent-runtime-ch/src/core_runtime.rs`, `crates/chv-agent-runtime-ch/src/restore_marker.rs` |
| Host probe/capability | `crates/chv-agent-core/src/inventory.rs` |
| CP/Store/BFF carriers and migration classification | `crates/chv-controlplane-service/src/{orchestrator,migration_core,migration_shared,migration,inventory}.rs`, `crates/chv-controlplane-store/src/{hugepage_inventory.rs,nodes.rs,lib.rs}`, `crates/chv-webui-bff/src/handlers/vms.rs` |
| Contracts/generated | `proto/controlplane/control-plane-node.proto` (generated later), `cmd/chv-controlplane/migrations/0114_vm_hugepages.sql`, `crates/chv-errors/src/lib.rs` |
| Documentation updated atomically with implementation | `docs/specs/cellhv-core-operation-model.md`, `docs/specs/cellhv-core-journal-executor.md`, `docs/specs/contracts/chv-cluster-api-v1.md`, `docs/specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md`, `docs/specs/contracts/chv-live-migration-v1.md` (§5.1 refusal table), `docs/specs/contracts/chv-cluster-compatibility-matrix-v1.md` (token semantics if qualification changes) |

The implementation adds every new `chv-live-migration-v1` §5.1
`MIGRATION_HUGE_PAGE_*` refusal code (`MIGRATION_HUGE_PAGE_UNSUPPORTED`,
`MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE`,
`MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED`,
`MIGRATION_HUGE_PAGE_POLICY_MISMATCH`) to
`crates/chv-controlplane-service/src/migration.rs`
`TERMINAL_MIGRATION_REFUSALS` and covers every one in the contract §5.1
terminal-classification test (plus the existing ADR-056 TLS test pattern), so
none spends retry budget. The original design gate itself changed only docs;
the follow-up implementation changes the production Rust, proto, generated
code, additive CP migration, and pinned migration hash described above, while
leaving historical migrations, lockfiles, and `CHANGELOG.md` untouched.

## 4. Required tests and evidence plan

Automated tests (non-live): model coherence/absent-field bytes and Core/legacy/
CP/BFF parity; BFF and CP update omitted-vs-null-vs-integer tri-state cases;
exact CH payload JSON; restore normalization/mismatch; sysfs and
`/proc/meminfo` parsing plus malformed/missing/withdrawal/freshness cases;
probe and reservation projection across Stopped/Created/Running/Paused/Failed,
failed/in-flight/ambiguous/`InspectRequired` delete tombstone retention and
proven-cleanup release, parallel starts, snapshot/restore reuse, migration
cutover dedupe and pre-send rollback; non-live update contract tests
(Created/Stopped/Failed accepted atomically with reservation delta;
Running/Paused/Unknown/transient refused `HUGE_PAGE_UPDATE_REQUIRES_STOPPED`
before persistence/config/VMM mutation) including legacy adapter parity and
immutability of all other tuning fields; typed refusals before journaling/VMM
effects including inventory-unavailable/size-unsupported/capacity/token-
absence mapping, `FEATURE_UNAVAILABLE` create/update token absence and
post-withdrawal/dispatch enforcement, shared terminal status/phase
classification, legacy direct refusal, and concurrent serialized
materialization capacity refusal; stop/start persistence; shared-memory
migration interaction and capability gating; CP migration preflight inventory
fast-fail vs node Core durable admission; new §5.1 terminal refusal
classification; CP migration `0114` repository tests.

Live nested-KVM qualification, if a host with provisioned 2 MiB/1 GiB
hugepage pools is available, records evidence in
`docs/evidence/performance-profile-slice2-1256.md` for: 2 MiB and 1 GiB exact
payload/allocation, insufficient-pool refusal, parallel-start reservation, stop/
start persistence/delete release, snapshot/restore preservation and mismatch
refusal, cross-node migration preservation and destination refusal (same-node
hugepage transfer is out of scope), and hugepages-only
(`memory_shared=false`) migration evidence for the open contract question. If
no such host is available, the evidence file records explicit non-claims and
keeps #1256 open; never record a partial run as qualified.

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
   explicit Core migration slot beyond 0019 and is not assumed here. Slice 2
   adds no node/Core read-only reservation-preflight endpoint; CP migration
   preflight stays inventory-based fast-fail and node Core admission remains
   authoritative.
