# Wave 10 B4.1 create-time reservations implementation plan (#1204)

**Status:** bounded implementation plan (2026-12-29), docs-only. This plan
does not implement, enable, advertise, qualify, or claim live CPU/memory
updates. It is the separately reviewed implementation-plan gate required by
the [B4.1 planning note](2026-12-27-1204-b4-1-create-time-reservations-planning-note.md)
and the [Wave 9 maintainer decisions](2026-12-29-wave9-maintainer-decisions.md)
§2.1 before any B4.1 production-code branch is opened.

**Baseline:** `origin/main@e7def497`. Current committed migration heads at this
baseline are Core `0020_iso_media_boot_order_operations.sql` and CP
`0116_vm_iso_media_boot_order.sql`; the next free committed slots are Core
`0021` and CP `0117`. CP `0117` is already claimed by in-flight `#1350`
node-enrollment work, so it is not a practical candidate for any future B4.1
migration even though B4.1 takes no migration at all. The older B4.1 note's
`0019`/`0114` heads and the issue body's `0019`/`0115` heads are stale (CP
`0115` was consumed by snapshot lifecycle linkage). **No Core or CP migration
slot is reserved or consumed by B4.1.**

**Authoritative inputs:**

- [ADR-052](../specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md)
  (create-time reservations and live-update boundaries)
- [B4 live compute implementation plan](2026-12-24-1204-b4-live-compute-implementation-plan.md)
- [B4.1 first-slice planning note](2026-12-27-1204-b4-1-create-time-reservations-planning-note.md)
- [Wave 9 maintainer decisions](2026-12-29-wave9-maintainer-decisions.md) §2.1
  (the seven recorded rulings) and §6 (non-claims)
- [Cloud Hypervisor reference](../specs/ops/cloud-hypervisor-reference.md)
- ADR-014 (additive proto/API evolution), ADR-016 (Core sole authority),
  ADR-017 (evidence-backed hypervisor support), and ADR-050 (core-managed /
  core-native only, no legacy live feature)

## 1. Scope, outcome, and explicit non-goals

**B4.1 outcome when implemented:** a VM can be created with validated,
immutable, canonical create-time CPU/memory reservation fields; the durable
Core definition, agent spec/adapter, NodeCache import/export, hypervisor data
types, Cloud Hypervisor create/rewrite/respawn payload, snapshot/restore
validation, and admission/placement demand projection preserve them or refuse
fail-closed. Existing unreserved VMs preserve their historical bytes and
stopped/next-boot behavior.

### In scope (bounded implementation surface)

- Canonical additive reservation model and strict validation in
  `cellhv-core-types` (`ComputeSpec` / `RawComputeSpec`).
- Additive JSON fields on `vms.definition_json`, agent/CP `vm_spec_json`,
  NodeCache import/export, runtime `vm-config.json`, and optional reservation
  fields on `VmConfig`; **no schema migration and no new durable table/column**.
- Core create/update admission, `UpdateVm` reservation immutability, native
  Core API parsing and `If-Match` preservation; old-agent support-report fence
  before journaling.
- Agent spec/adapter/NodeCache translation without stripping or inventing
  reservations; running live compute updates remain typed unsupported.
- Cloud Hypervisor create payload and stopped rewrite/respawn payload:
  explicit CPU `max_vcpus` and ACPI memory `hotplug_size` when reserved;
  byte-identical payloads when unreserved.
- Snapshot/restore strict reservation normalization and equality refusal.
- Cross-host migration fail-closed refusal **before journaling** for
  reservation-bearing or pending-resize VMs.
- Admission/placement demand projection that charges reserved maxima by
  default wherever a VM definition/spec is evaluated, with fail-closed refusal
  where the durable carrier is unavailable.
- Focused tests, docs/contract updates limited to internal plan/evidence
  notes, and the validation ladder in §10.

### Explicit non-goals and non-claims

- **No B4.2 live execution:** no running-VM `/vm.resize` call, no live
  convergence operation, no live gate, no new operation kind, no live
  progress execution, and no change to the existing typed unsupported refusal
  for running compute changes.
- **No B4.3 qualification claim:** unit/fake-adapter tests are not nested-KVM
  or guest-online qualification.
- **No B4.4 enablement:** no feature token, no `HostCapabilities` flag flip,
  no compatibility-matrix/user-facing token, no CP/BFF/UI/CLI reservation or
  live editing, no migration advertisement, and no documentation claim of
  support. `HostCapabilities.live_update_vcpus` and
  `HostCapabilities.live_update_memory` remain `false`.
- **No `ResizeVmRequest` proto change in B4.1:** the recorded additive
  `optional uint64 expected_generation = 7` (field 6 is already
  `desired_balloon_bytes`) belongs to B4.2/B4.4 CAS work, not B4.1.
- **No `virtio-mem` support:** recognized at parse, rejected at create with a
  typed unsupported error until a separate qualification lane.
- **No overcommit policy:** charging reserved maxima is conservative
  admission accounting, not a host-RAM guarantee or overcommit decision.
- **No reservation expansion/shrink after create:** ceilings are immutable;
  raising a ceiling requires VM recreation.
- **No migration slot:** B4.1 takes no Core/CP migration; if implementation
  proves a durable column necessary, stop, write a reviewed plan, reserve the
  then-next free slot, pin the immutable migration, and update the phase D
  migration table.

## 2. Canonical data formats and invariants

### 2.1 Domain JSON (Core definition / compute)

Additive to `ComputeSpec` (absent fields are omitted from serialized bytes so
pre-B4.1 definitions remain byte-identical):

```json
{
  "vcpus": 4,
  "memory_bytes": 4294967296,
  "max_vcpus": 16,
  "max_memory_bytes": 17179869184,
  "memory_hotplug_method": "acpi"
}
```

- Field names are exactly `max_vcpus`, `max_memory_bytes`,
  `memory_hotplug_method` (snake_case, additive to `compute`).
- Canonical method values in domain JSON are lowercase: `"acpi"` and
  `"virtio-mem"`.
- Domain/agent strict boundaries reject unknown fields. `ComputeSpec` keeps
  `deny_unknown_fields`; `RawComputeSpec` adds the same additive fields and
  flows through `TryFrom`/`validate`.
- Agent `VmSpec` remains serde-tolerant for historical absent fields, but any
  supplied reservation field is strictly validated and converted; it must
  never be ignored or stripped. CP `AgentVmSpec` serializes the same additive
  keys only when non-default/configured.
- NodeCache import/export and cache projection preserve the additive fields in
  `vm_spec_json`/fragment JSON; absent stays absent.
- Observed/runtime `vm-config.json` carries the Cloud Hypervisor payload shape,
  not the domain JSON.

### 2.2 Cloud Hypervisor payload shape

The pinned Cloud Hypervisor spellings are PascalCase and are emitted only at
the runtime adapter boundary:

- CPUs: `boot_vcpus = compute.vcpus`; `max_vcpus = max_vcpus` when reserved,
  otherwise `max_vcpus = compute.vcpus` (historical behavior). Configured or
  generated topology must be consistent with the reservation ceiling, not
  only the current boot count.
- Memory reservation: `memory.size = compute.memory_bytes`,
  `hotplug_method = "Acpi"`, and
  `hotplug_size = max_memory_bytes - memory_bytes` (checked subtraction).
  Never emit `hotplugged_size` for ACPI.
- Unreserved memory: omit both `hotplug_method` and `hotplug_size`, preserving
  exact historical payload bytes.
- `VirtioMem` is never emitted in B4.1; `virtio-mem` is rejected before
  payload construction.
- No alignment rounding is performed. Do not invent an alignment constant
  without pinned Cloud Hypervisor/guest evidence; B4.1 preserves exact checked
  headroom and rejects overflow. Any fixed alignment rule is added only when
  the B4.3/qualified version reference pins it, and unaligned values are then
  rejected rather than rounded.

### 2.3 Reservation invariants

1. **Absent means unreserved.** All three reservation fields absent preserve
   historical serialized JSON, payload bytes, and effective ceilings
   (`max_vcpus == vcpus`, `max_memory_bytes == memory_bytes`, no memory
   hotplug keys).
2. **Strict positive headroom when explicitly supplied.** An explicit
   `max_vcpus` must satisfy `max_vcpus > vcpus`; an explicit
   `max_memory_bytes` must satisfy `max_memory_bytes > memory_bytes`.
   Explicit zero-headroom fields (equal to current) are rejected, not
   normalized away.
3. **Bounds.** `vcpus >= 1`, `memory_bytes >= 1`, `max_vcpus` within
   `validate_vcpu_count`'s architecture ceiling (8192 on x86_64 Linux KVM, 255
   on other supported targets), and `max_memory_bytes` within the existing
   reviewed 1 TiB CHV ceiling. All differences and projections use checked
   arithmetic and reject overflow.
4. **Method coherence.**
   - A non-default memory reservation (`max_memory_bytes > memory_bytes`)
     with omitted method canonicalizes the durable definition to explicit
     `"acpi"` so the stored form records the reservation method.
   - Supplying any explicit `memory_hotplug_method` when there is no memory
     reservation/headroom (including `"acpi"`) is rejected before
     normalization.
   - An unreserved historical definition with all reservation fields absent
     remains valid unreserved with no method configured. The ruling's
     "omitted method is invalid on an unreserved VM" applies to an explicit
     reservation request that supplies reservation fields with no headroom
     (already rejected as explicit zero-headroom); it does not invalidate
     historical unreserved definitions (which carry no method and no
     reservation fields), and an omitted method with nonzero headroom
     canonicalizes to explicit `"acpi"`.
   - `"virtio-mem"` is recognized by parse/type but rejected at every B4.1
     create/update/import entry with a typed unsupported error; it is never
     stored as executable or treated as `"acpi"`.
5. **Topology coherence.** When topology is configured, its product/CPU IDs
   must accommodate the effective ceiling `max_vcpus` (or `vcpus` when
   unreserved) under existing topology validation rules. A ceiling that cannot
   fit topology is rejected at create. Existing unreserved behavior is
   unchanged.
6. **Immutability after create.** `max_vcpus`, `max_memory_bytes`, and
   `memory_hotplug_method` are immutable definition fields. `UpdateVm` and
   legacy resize adaptation may change only current `vcpus`/`memory_bytes`
   within the existing ceiling and must reject any reservation-field change
   before journaling or side effects. Stopped/next-boot updates preserve the
   reservation and adjust reserved memory headroom from the immutable ceiling;
   over-ceiling targets are rejected.
7. **Preservation/fail-closed.** A persisted payload/config whose reservation
   disagrees with the durable definition, a snapshot whose normalized config
   differs, or a target missing supported reservation carriage is refused; it
   is never silently stripped, downgraded, or normalized to a different
   capacity.

## 3. Old-agent support-report fence (release-blocking, no public token)

**Hazard:** pre-B4.1 agents deserialize `VmSpec` tolerantly and would ignore
non-default reservation fields, creating an unreserved VM while Core/CP
believe a reservation exists. B4.1 must refuse non-default reservation
create/update before journaling and before any agent/VMM side effect when
target support is not proven.

### 3.1 Internal carrier (additive internal report, not a capability token)

- Extend `proto/controlplane/control-plane-node.proto` `NodeInventory` with an
  **internal additive boolean** `bool compute_reservation_support = 22;`
  (next free field number after `hugepage_inventory = 21`). Doc comment must
  state it is an internal support-report fence, default false, ignored by
  older control planes, and **not** a compatibility-matrix or feature
  capability token. Regenerate through the workspace build (`gen/rust` never
  hand-edited); separately review this additive internal carrier under ADR-014
  in the implementation PR.
- Agent `InventoryReporter::build_inventory` reports `true` only when the
  running agent/runtime composition actually carries reservation support
  (spec/adapter/Core runtime `VmConfig`/CH payload carriage). Pre-B4.1 agents
  omit it (proto default `false`); a downgraded agent reports/decodes `false`.
  Absence/false withdraws support on the next inventory cycle (not COALESCEd).
- Do **not** add any string to `ServiceVersions.feature_capabilities`, do not
  add a `live-update-*` token, do not store the fence in
  `node_feature_capabilities`, and do not surface it in compatibility docs,
  BFF/API capabilities, or UI.
- CP persists/observes the fence only in its in-memory node admission cache
  (no CP migration); every fresh inventory report replaces it, and CP
  restart / stale inventory / absent report makes support **unproven**
  (fail closed) until a fresh positive report arrives.
- Core proves local runtime support through an internal default-false
  process-local support report supplied by the agent composition (not
  serialized in public `HostCapabilities` or native API responses). Core
  admission consults it before journaling; tests/fakes default false unless a
  test explicitly supplies a positive report.

### 3.2 Refusal contract

- Native Core create/update with any non-default reservation and local support
  report unproven/false fails before journaling with a typed refusal (e.g.
  `ChvError::Unsupported`/`Precondition` code
  `COMPUTE_RESERVATION_SUPPORT_UNPROVEN`) and leaves no operation row, VM
  row, event, or agent/VMM side effect.
- CP create/desired-state dispatch with non-default reservation fields and
  target support absent/false/stale fails before dispatch/acceptance with a
  typed precondition refusal; the target node is not mutated and no
  reservation-bearing spec is sent to an older agent.
- An old agent never receives a reserved spec through any supported path.
  The target Core re-checks the report under its admission boundary
  (defense in depth).

## 4. Validation and refusal contracts by boundary

| Boundary | Required behavior | Refusal timing |
|---|---|---|
| `cellhv-core-types` model/serde | Absent fields byte-compatible unreserved; strict unknown fields; bounds/overflow/zero-headroom/method/topology validation; canonicalize omitted method with nonzero memory headroom to `acpi`; recognize and reject `virtio-mem` | Before operation acceptance/construction |
| Core native API create/update | Parse additive fields; keep `If-Match`; preserve stopped/next-boot `UpdateVm`; enforce support fence; reject non-default reservation on update | Before journaling; no side effects |
| Core operations / store | `UpdateVm` reservation equality; create validates immutable reservation; `definition_json` round-trip/reopen; pre-B4.1 definitions read unreserved | Before journaling/persistence; no mutation on refusal |
| Agent `VmSpec` / legacy adapter / NodeCache | Tolerant of absent; strict on supplied malformed/unsupported values; translate create/update/resize preserving reservations; reject immutable reservation changes; never guess/strip | Before Core intent/journal; on import reject/carry |
| `chv-hypervisor-api::VmConfig` | Optional reservation fields with absent defaults; `VmInfo` observability unchanged; host live capability flags unchanged | Before adapter side effect |
| CH payload build/rewrite/respawn | Emit reserved `max_vcpus`/`Acpi`/exact `hotplug_size`; never `hotplugged_size`; omit keys unreserved; preserve reservation on rewrite/respawn; reject incoherent inputs | Before VMM create/rewrite side effect |
| Snapshot/restore (`restore_marker.rs`) | Strict allowlist normalization of `max_vcpus`, `hotplug_method`, `hotplug_size`; PascalCase payload values; ACPI/virtio-mem constraints; equality with persisted reservation/definition; memory-ranges bound includes reserved region safely | Before restore/activation; mismatch fails closed |
| Migration (`core_runtime.rs`, CP/ Core admission) | Reservation-bearing or pending-resize VM refuses cross-host migration before journaling; never strip/downgrade | Before migration journal/record/intent or dispatch |
| Placement/admission | Charge `max_vcpus`/`max_memory_bytes` effective maxima; refuse if reservation-bearing demand cannot be derived from durable carrier | Before placement/acceptance; no current-only undercharge |

### 4.1 Typed refusal codes (implementation contract)

Where `ChvError` has no dedicated variant, use existing
`InvalidArgument`/`Precondition`/`Unsupported`/`FeatureDisabled` mapping with
stable codes and no panics. Planned codes/messages:

- `compute.max_vcpus` / `compute.max_memory_bytes` invalid bounds,
  zero-headroom, overflow, topology mismatch, or incoherent method →
  `InvalidArgument` naming the field.
- `compute.memory_hotplug_method = "virtio-mem"` → typed unsupported refusal
  (`Unsupported` / `COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED`); `"acpi"` with
  no reservation/headroom → `InvalidArgument`.
- Support fence absent/false/stale at Core or CP →
  `COMPUTE_RESERVATION_SUPPORT_UNPROVEN` precondition/unsupported refusal
  before journaling.
- `UpdateVm` reservation-field change → `InvalidArgument` (immutable compute
  reservation) before journaling.
- Snapshot/restore/persisted-config reservation mismatch or unknown field →
  typed mismatch/precondition refusal; no restore.
- Cross-host migration of reservation-bearing or pending-resize VM →
  `COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED` precondition refusal before
  journaling/dispatch.

## 5. Implementation surface by package/file

### 5.1 Model and JSON (`crates/cellhv-core-types/src/lib.rs`)

- Add optional `max_vcpus: Option<u32>`,
  `max_memory_bytes: Option<u64>`,
  `memory_hotplug_method: Option<MemoryHotplugMethod>` to `ComputeSpec` with
  `#[serde(default, skip_serializing_if = "Option::is_none")]` and matching
  `RawComputeSpec` inputs. Add a typed method enum with lowercase serde
  `"acpi"`/`"virtio-mem"` and a CH-payload mapping to `"Acpi"`/`"VirtioMem"`.
- Add focused reservation helper/module (if extracted, re-export from crate
  root): checked headroom, effective ceiling projection
  (`effective_max_vcpus`, `effective_max_memory_bytes`), method
  canonicalization on create, and validation. Keep `HostCapabilities` flags
  default false. Do not change `UpdateVmEffect` for B4.1.
- Extend topology validation call so configured topology is checked against
  effective `max_vcpus`; preserve unreserved `vcpus` behavior.
- Ensure `ComputeSpec::new_with_placement` and all constructors preserve
  unreserved defaults; add a reservation-aware constructor used by adapters
  rather than silently dropping fields.

### 5.2 Core operations/store/API

- `crates/cellhv-core-operations/src/lib.rs`: create admission validates
  reservation inputs; `UpdateVm` immutable checks compare reservation fields
  for equality against current and allow current compute changes only within
  ceiling; consult internal support report before journaling non-default
  reservation create/update; cross-host `MigrateVm` admission refuses
  reservation-bearing or pending-resize VM before journaling.
- `crates/cellhv-core-store/src/lib.rs`: no migration. Confirm
  `definition_json` round-trips additive fields and reopen validation accepts
  them; fixture/tests prove pre-B4.1 JSON reads unreserved. Add only existing
  event/projection helpers as needed; no new table/column.
- `crates/cellhv-core-api/src/lib.rs`: `VmMutationBody`/`VmDefinition` serde
  already carries additive `ComputeSpec`; ensure strict unknown-field and
  `If-Match` behavior stays intact, map new refusals to stable API errors;
  keep `GET /v1/host/capabilities` unchanged (live flags false, no reservation
  token).

### 5.3 Agent spec, adapter, NodeCache, internal report

- `crates/chv-agent-core/src/spec.rs`: add optional reservation fields to
  `VmSpec` (serde-tolerant absent, strict supplied validation, skip absent on
  serialize); validate bounds/method/zero-headroom and reject `virtio-mem`
  at create with typed unsupported.
- `crates/chv-agent-core/src/legacy_core_adapter.rs`: `convert_create_spec`
  builds reservation-aware `ComputeSpec`; `adapt_legacy_vm_update` /
  `adapt_legacy_vm_resize` construct compute from current reservation, allow
  only current within ceiling, preserve ceiling/method, and reject
  reservation changes before intents. Keep existing running live refusal.
- `crates/cellhv-nodecache-migration/src/lib.rs`: preserve reservation fields
  in `LegacyVmSpec`/cache import-export and projection; absent stays absent;
  supplied unsupported/malformed values fail import rather than drop.
- `crates/chv-agent-core/src/inventory.rs`: report internal
  `compute_reservation_support = true` only when runtime composition carries
  reservation support; no token in `build_versions`/`feature_capabilities`.
- `proto/controlplane/control-plane-node.proto` + generated Rust: additive
  internal `bool compute_reservation_support = 22;` on `NodeInventory`
  (ADR-014 review; workspace regeneration). No `ResizeVmRequest` change.

### 5.4 Hypervisor data and runtime payload

- `crates/chv-hypervisor-api/src/lib.rs`: add optional reservation fields to
  `VmConfig` (or a nested optional reservation struct) with absent defaults;
  keep `VmInfo` fields/semantics and host capability flags unchanged. Update
  test constructors with explicit absent defaults.
- `crates/chv-agent-runtime-ch/src/process.rs`:
  - `build_cpus_config`: `boot_vcpus=config.cpus`, `max_vcpus=reserved max or
    cpus`; topology sized/validated for ceiling; unreserved bytes unchanged.
  - `build_vm_create_payload`: for reserved memory emit explicit
    `hotplug_method="Acpi"` and exact checked `hotplug_size`; never emit
    `hotplugged_size`; omit keys unreserved.
  - `rewrite_persisted_compute_payload`: move only current
    `boot_vcpus`/`memory.size`, preserve `max_vcpus`/method/topology ceiling,
    recompute `hotplug_size = max_memory_bytes - new memory.size`; reject
    shrink/strip/inconsistent config; unreserved retains historical
    `max==boot`.
  - Respawn/start/restart rebuild from durable definition/persisted config
    with reservation intact even when current is below ceiling.
  - Runtime entry rejects `virtio-mem` and incoherent reservation inputs
    before VMM calls.
- `crates/chv-agent-runtime-ch/src/restore_marker.rs`: extend strict
  normalization/allowlist to validate `max_vcpus`, `hotplug_method`
  (`Acpi` allowed; `VirtioMem` recognized but rejected unsupported in B4.1),
  `hotplug_size`, ACPI constraints, and equality with persisted reservation;
  extend `snapshot_memory_ranges_max_bytes` to include reserved region with
  checked arithmetic; fail closed on mismatch/unknown/downgrade.
- `crates/chv-agent-runtime-ch/src/core_runtime.rs`: build `VmConfig` at create
  and migration destination staging with reservation fields preserved;
  add pre-journaling migration refusal for reservation-bearing or
  pending-resize VMs (source and destination), while still constructing
  fail-closed validation for any unexpected payload.

## 6. Admission/placement charging (ruling 5)

- Add one shared effective-demand projection: admission/placement charges
  `effective_max_vcpus = max_vcpus.unwrap_or(vcpus)` and
  `effective_max_memory_bytes = max_memory_bytes.unwrap_or(memory_bytes)`.
  The reservation is a ceiling for accounting, not a host-allocation
  guarantee; no overcommit policy is introduced.
- Core/CP policy code that builds `PlacementRequest.cpu_count`/`memory_bytes`
  must use reserved maxima whenever the VM definition/spec is available.
  Placement committed-capacity computation and candidate comparisons must not
  undercharge a reservation-bearing VM by current allocation.
- Because B4.1 adds no CP durable reservation column and CP/BFF reservation
  creation is B4.4, CP must **refuse fail-closed** any reservation-bearing
  spec it cannot faithfully derive/charge from an existing durable carrier
  (no current-only placement, no silent drop). A later CP durable carrier
  requires the ruling-7 stop/review/slot process.
- Add unit tests proving reserved maxima are charged and overcommit is not
  implied.

## 7. Snapshot/restore and migration fail-closed contracts

### 7.1 Snapshot/restore

- Snapshot config is normalized under a strict allowlist; reservation fields
  must round-trip with exact canonical equality to the persisted config and
  durable definition (`max_vcpus`, `hotplug_method`, `hotplug_size`).
- ACPI: `hotplug_method="Acpi"` only with positive `hotplug_size` matching
  `max_memory_bytes - memory_bytes` from the durable definition; no
  `hotplugged_size` for ACPI. `VirtioMem`/unknown/mismatched values refuse
  restore in B4.1.
- Unreserved configs must have no hotplug keys; a snapshot attempting to add
  or strip reservation capacity fails closed.
- Snapshot `memory-ranges` artifact sizing derives from snapshot config plus
  reserved region with checked arithmetic and absolute ceiling; never
  under-bound or overflow.
- Restore never silently strips or downgrades a reservation and never writes
  a repaired capacity.

### 7.2 Cross-host migration

- Any cross-host migration of a VM whose definition carries non-default
  reservation fields is refused **before journaling** (Core `MigrateVm`
  admission/record write and CP migration preflight/acceptance) and before
  any destination staging or dispatch, with the typed refusal in §4.1.
- "Pending-resize" is detected conservatively from durable state: a
  nonterminal `UpdateVm`/`ResizeVm` operation for the VM, or any durable
  operation event marking incomplete live-compute progress. Refuse before
  journaling even if the VM is currently unreserved; never infer convergence.
- Destination migration config construction preserves reservation fields if a
  same-host/non-cross-host defined path constructs it, but cross-host
  reservation-bearing migration remains refused in B4.1. Never drop or
  downgrade reservation fields during staging.

## 8. Retryable operation / durable per-dimension progress contract (B4.2/B4.4 boundary)

B4.1 implements no live progress execution. It must not preclude or falsely
implement the recorded ruling 4 model:

- The existing `UpdateVm` operation is the single authority operation for
  future live compute changes; CPU and memory progress are tracked on that
  operation across retries, converging only the remaining dimension.
- Durable progress uses existing operation events (no migration): additive
  operation-scoped progress events carry dimension (`cpu`/`memory`),
  target/observed values, and phase (`send`/`verified`/`partial`/`ambiguous`)
  without secrets/host paths. Reopen/replay must preserve them idempotently.
- A same-desired no-op `UpdateVm` must not report converged while observed
  state differs; it requires inspection/retry and preserves idempotence.
- Retry inspects progress and never repeats a confirmed dimension; post-send
  unknown remains non-terminal/inspectable, not a blind resend or success.
- `ResizeVmRequest.expected_generation = 7` CAS and live gating are B4.2/B4.4
  only; no proto change and no live gate/token in B4.1.
- B4.1 migration fail-closed detects pending-resize conservatively from these
  durable operation/event markers if present.

## 9. Rollback and fail-closed behavior

- **No migration rollback exists or is needed**: reservations live in existing
  JSON carriers and events; no schema version bump is introduced.
- **Fail closed on every uncertainty:** absent/stale support report, malformed
  or unknown reservation JSON, missing durable reservation in CP placement,
  snapshot/payload mismatch, migration of reservation-bearing or
  pending-resize VM, and unproven destination support all refuse without
  side effects.
- **Downgrade posture:** old binaries use strict `deny_unknown_fields` on
  `ComputeSpec` and will reject definition JSON containing reservation fields
  rather than silently dropping them; tolerant old agents are fenced out of
  reserved specs by the support report. Rollback is disabling/unwinding
  reservation usage or restoring a pre-reservation backup/definition, never
  stripping fields in place.
- **No silent repair:** never normalize a mismatch into different capacity,
  never rewrite `max_vcpus` to `boot_vcpus`, never emit `hotplugged_size` for
  ACPI, and never treat `virtio-mem` as `acpi`.

## 10. Test plan and validation ladder

### 10.1 Focused tests

| Area | Required tests |
|---|---|
| Model/validation | Absent fields serialize/deserialize byte-compatibly unreserved; unknown-field rejection; zero/negative/overflow; vCPU arch cap and 1 TiB ceiling; explicit zero-headroom reject for CPU and memory; omitted method with nonzero memory headroom canonicalizes to `acpi`; explicit method with no headroom rejected; historical unreserved absence valid; `virtio-mem` recognized and rejected typed unsupported; topology/ceiling coherence; checked headroom |
| Core operations/store/API | Create with reservation persists/round-trips/reopens; pre-B4.1 definition reads unreserved; `UpdateVm` reservation changes rejected before journaling; stopped current-in-ceiling accepted and over-ceiling rejected; `If-Match` preserved; support-fence refusal before journaling leaves no operation/event/side effect; `GET /v1/host/capabilities` live flags false and no reservation token |
| Agent spec/adapter/NodeCache | Tolerant absent legacy spec; strict supplied malformed/unsupported; legacy create/update/resize adapter parity preserves reservation and never strips; update immutable reservation rejected; NodeCache import/export round-trip and absent stays unreserved; inventory reports internal support only on capable composition and advertises no token |
| CH payload/rewrite/respawn | Golden bytes unchanged for unreserved CPU/memory/topology; reserved CPU emits `max_vcpus`/ceiling topology; reserved memory emits explicit `Acpi` + exact `hotplug_size`; no `hotplugged_size`; stopped rewrite preserves reservation and recomputes `hotplug_size`; respawn below ceiling preserves reservation; unreserved rewrite retains `max==boot` |
| Snapshot/restore | Strict normalize/equality preserves reservation; mismatch/unknown/inconsistent ACPI/virtio-mem fails closed; unreserved snapshot cannot gain reservation; snapshot memory-ranges bound includes reserved region safely; restore never strips/downgrades |
| Migration/admission | Cross-host migration of reservation-bearing or pending-resize VM refused before journaling/dispatch/staging; source/destination config assembly never drops reservation; placement charges reserved maxima and refuses unprojectable CP reservation spec; no overcommit policy implied |
| Regression/non-claims | `HostCapabilities.live_update_vcpus/live_update_memory` remain false; no tokens advertised; running live compute still typed unsupported before side effect and never implicitly restarted; legacy authority has no live feature; existing stopped/next-boot/snapshot tests stay green |

### 10.2 Validation gates before B4.2

Targeted first, then full repository gates:

```bash
cargo check -p cellhv-core-types
cargo test -p cellhv-core-types
cargo clippy -p cellhv-core-types --all-targets -- -D warnings
# repeat targeted check/test/clippy for:
# cellhv-core-operations, cellhv-core-store, cellhv-core-api,
# chv-agent-core, cellhv-nodecache-migration, chv-hypervisor-api,
# chv-agent-runtime-ch, chv-controlplane-store, chv-controlplane-service

cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo clippy --workspace -- -D warnings
cargo build --workspace
make docs-check
python3 -B scripts/check-docs-links.py
```

Also require migration-immutability checks proving no Core/CP migration was
added or edited (`tests/fixtures/immutable-migrations.sha256` unchanged) and an
explicit statement that no migration slot was consumed. If the additive
internal proto fence is implemented, include regenerated `gen/rust` diff and
ADR-014 review note.

## 11. High-risk disclosure and acceptance gates

**High-risk areas (implementation PR must disclose):** mixed-version safety
fence / tolerant agent deserialization; lifecycle and admission authority
before journaling; Cloud Hypervisor payload changes affecting VMM capacity;
snapshot/restore config validation; migration fail-closed admission;
admission/placement capacity accounting. No production enablement or token is
claimed.

**B4.1 merge acceptance gates:**

1. All seven Wave 9 §2.1 rulings are implemented/tested as scoped above;
   rulings 3/4 remain documented B4.2/B4.4 boundaries with no proto change in
   B4.1.
2. Docs-only baseline remains docs-only; implementation diff contains **no
   migration files and no migration-slot reservation**, and no public
   capability token or `HostCapabilities` flag change.
3. Support fence proven before journaling in Core and CP; no old agent can
   receive a reservation-bearing spec; refusal is typed and side-effect free.
4. Exact unreserved payload/definition/snapshot bytes remain unchanged;
   reserved create/rewrite/respawn payload has exact checked capacity.
5. Snapshot/restore preserves or refuses; cross-host migration of
   reservation-bearing or pending-resize VMs refuses before journaling.
6. Placement/admission charges reserved maxima or refuses fail-closed where
   demand cannot be projected.
7. Targeted plus full validation ladder passes; independent read-only review
   returns `NO FINDINGS`; high-risk disclosure and verification evidence are
   linked in the implementation PR.
8. B4.1 evidence enables no live gate/token and makes no B4.2/B4.3/B4.4,
   guest-online, migration, snapshot-support, host-RAM, or release
   qualification claim.
