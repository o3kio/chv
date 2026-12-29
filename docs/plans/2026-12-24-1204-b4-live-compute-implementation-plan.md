# B4 live CPU/memory implementation plan (#1204)

**Status:** bounded execution plan (2026-12-24), recorded before implementation.
This plan implements the merged design in
[ADR-052](../specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md); it does
not itself implement, enable, advertise, or qualify live CPU/memory updates.

**B4.1 planning note (Wave 7 Lane L5, 2026-12-27):**
[`2026-12-27-1204-b4-1-create-time-reservations-planning-note.md`](2026-12-27-1204-b4-1-create-time-reservations-planning-note.md)
narrows this plan to the create-time reservation first slice and records the
current baseline, compatibility/fail-closed rules, and evidence gates. The §9
maintainer rulings are recorded in
[`2026-12-29-wave9-maintainer-decisions.md`](2026-12-29-wave9-maintainer-decisions.md)
§2.1; the B4.1 note remains planning only and implements nothing.

**Baseline:** `origin/main` at `f1cd078a`; ADR-052 design merged via PR #1221.
Core schema is `crates/cellhv-core-store` and CP schema is
`cmd/chv-controlplane/migrations` (current heads: Core
`0017_network_attachment_operations.sql`, CP
`0107_node_feature_capabilities.sql`). P7-5/P7-6 migration reservations are
recorded in
[`2026-12-24-day2-phase-d-migration-rehome-plan.md`](2026-12-24-day2-phase-d-migration-rehome-plan.md).

**Authoritative inputs:** ADR-052; ADR-014 (additive proto/schema); ADR-016
(Core sole authority); ADR-017 (evidence-backed hypervisor support); ADR-050
(core-managed/core-native only, no legacy live feature); and the phase D plan
for migration-slot and sequencing constraints.

## 1. Scope and non-claims

This plan covers only B4.1 through B4.4 from ADR-052:

- **B4.1** create-time reservation schema, validation, persistence, Cloud
  Hypervisor payload, and preservation across stop/start, restart, snapshot,
  and migration-config construction;
- **B4.2** Core/runtime live compute convergence behind a default-off internal
  gate, including journaling, per-dimension ordering, partial failure, and
  ambiguity handling;
- **B4.3** nested-KVM lab qualification against the pinned Cloud Hypervisor
  version and explicit guest matrix;
- **B4.4** additive feature tokens, CP/BFF/operator enablement, native API,
  CLI, Web UI, and documentation only after B4.3 evidence exists.

Current truth that this plan must preserve until the relevant slice lands:

- `HostCapabilities.live_update_vcpus` and
  `HostCapabilities.live_update_memory` remain `false`.
- No `live-update-vcpus` or `live-update-memory` token is advertised; an
  absent token is refusal.
- Running VMs needing a live compute change are refused with a typed
  unsupported error before any side effect and are never implicitly restarted.
- Stopped/next-boot compute convergence through Core `UpdateVm` remains
  unchanged, including the existing Cloud Hypervisor payload for unreserved
  VMs.
- The legacy direct `ResizeVm`/Cloud Hypervisor `vm.resize` compatibility path
  is not a supported live path and is never used to claim or expose this
  feature. The new live path never reuses
  `ProcessCloudHypervisorAdapter::resize_vm`, which persists the target before
  calling the VMM.
- Legacy authority mode receives no live compute capability or fallback.
- #1050 remains open/no-go; retirement checklist row 7 stays **Closed** only
  for stopped/next-boot compute updates. No release, qualification, host-RAM
  guarantee, guest-online, migration, snapshot, or virtio-mem claim is made by
  this plan.
- No new migration is invented in advance. Existing `vms.definition_json` /
  `vm_spec_json` JSON carriers and the existing `events` table are preferred.

## 2. Sequencing against P7-5 and P7-6

P7-5 is expected to consume Core migration `0018` and CP migration `0108`;
P7-6 consumes CP `0109` and may consume Core `0019` only if implementation
requires it. B4 must not take any of those slots.

### Can proceed in parallel now

- Additive reservation type/validation helpers and unit tests that do not edit
  migration files, lifecycle dispatch, CP migration code, or the shared
  migration/lifecycle files owned by P7-5/P7-6.
- Pure payload/restore-marker normalization helpers in new focused modules
  with unit tests, provided the final wiring is rebased onto the landed
  P7-5/P7-6 tree.

### Must wait for P7-5/P7-6 merges (or a reviewed rebase)

- Any change to `crates/chv-agent-runtime-ch/src/core_runtime.rs` migration
  validation/config construction and `restore_marker.rs` snapshot/migration
  cross-checks.
- Any change that touches the shared `proto/controlplane/control-plane-node.proto`
  lifecycle surface (`ObserveVmCoreState`, migration observation, re-home) or
  CP `lifecycle.rs`/`orchestrator.rs` dispatch and migration-slot files.
- B4.2 live execution and B4.4 CP/BFF enablement. These add another Core
  operation path, proto field, and dispatch gate; stacking them on unmerged
  P7-5/P7-6 would hide conflicts in the highest-risk lifecycle code.
- If a durable reservation column or per-dimension schema row is proven
  necessary (see §3), wait for the actual P7-5/P7-6 migration outcome and use
  only the then-next free slot.

### Migration-slot rule if a migration is later proven necessary

- Core: `0019` only if P7-5 used `0018` and P7-6 did not use `0019`; otherwise
  the next free slot after the landed P7-6 outcome.
- CP: `0110` only if P7-6 used `0109`; otherwise the next free slot after the
  landed outcome.
- Do not edit any pinned migration. Register Core migrations in
  `crates/cellhv-core-store/src/lib.rs`, pin every new file in
  `tests/fixtures/immutable-migrations.sha256`, and update the phase D
  migration table before use. No migration is planned for B4.1, B4.2, or B4.4
  unless implementation evidence proves JSON + events are insufficient.

## 3. Data model and compatibility decisions

Reservation fields are part of `ComputeSpec`, additive and strictly validated:

```text
compute.vcpus
compute.memory_bytes
compute.max_vcpus                 optional u32
compute.max_memory_bytes          optional u64
compute.memory_hotplug_method     optional enum ("acpi", "virtio-mem")
```

Recorded canonical rules (2026-12-29; see §9 and
[`2026-12-29-wave9-maintainer-decisions.md`](2026-12-29-wave9-maintainer-decisions.md)
§2.1):

- Missing reservation fields mean **unreserved** and preserve pre-B4 bytes and
  behavior. Do not materialize reservations for existing definitions.
- `max_vcpus >= vcpus >= 1`; `max_vcpus <= 8192` on x86_64 Linux KVM and
  `<= 255` on other supported targets, matching existing restore-marker bounds.
- `max_memory_bytes >= memory_bytes >= 1`; `max_memory_bytes` bounded by the
  reviewed 1 TiB ceiling; all differences and additions use checked arithmetic.
- `memory_hotplug_method` is rejected when max memory equals current memory
  (zero reservation), and is never silently inferred for an unreserved VM.
  When a non-zero memory reservation omits the method, normalize the durable
  Core definition to explicit `acpi`; if the caller supplies a method without
  headroom, reject it rather than silently normalize.
- Only `acpi` is executable in B4.1-B4.3. Parse `virtio-mem` as a recognized
  reserved value but reject it at every entry/execution boundary with typed
  `Unsupported` until its own qualification; never silently fall back to ACPI.
- Reservation fields are immutable after create. `UpdateVm` rejects changes to
  `max_vcpus`, `max_memory_bytes`, or `memory_hotplug_method` before
  journaling/persistence, alongside the existing immutable fields.
- Topology, when configured, must define the maximum CPU capacity consistently
  with Cloud Hypervisor/restore-marker rules; a live resize never redefines
  topology. Generated nested topology must be sized for the maximum capacity,
  not the current boot count.
- Domain JSON uses the ADR-052 lowercase wire names; the Cloud Hypervisor
  payload maps them to its pinned spellings (`Acpi` / `VirtioMem`). No field
  numbers or existing wire spellings are reused.

### Rolling-upgrade hazard and required fence

Older agents deserialize `VmSpec` tolerantly and would ignore non-default
reservation fields, creating an unreserved VM while Core believed a
reservation existed. B4.1 must not allow that silent drop. Two acceptable
resolutions, to be ruled before public create acceptance:

1. keep non-default reservation creation behind an internal default-off
   capability/report fence (not advertised, no public token) until B4.4; or
2. keep the fields internal-only/unreachable outside qualified same-version
   lab tests until B4.4.

The recommendation is (1): Core/CP admission must prove the target agent
supports reservation carriage before journaling a non-default reservation.
This is an internal safety fence, not a capability advertisement.

## 4. B4.1 - schema and create-time reservation substrate

**Outcome:** VMs can be created with validated immutable reservations, Cloud
Hypervisor receives explicit capacity, and every persisted/snapshot/migration
carrier preserves it. No live execution, token, UI, or capability flag changes.

**Packages/files:**

- `crates/cellhv-core-types/src/lib.rs` (or a new focused module re-exported
  there): extend `ComputeSpec` and `RawComputeSpec`, add validated reservation
  helpers/constants, keep `HostCapabilities` defaults false, extend
  `UpdateVmEffect` only if B4.2 requires it (not in B4.1).
- `crates/cellhv-core-operations/src/lib.rs`: extend `UpdateVm` immutable-field
  checks with reservation equality; add create/update validation tests.
- `crates/cellhv-core-store/src/lib.rs`: confirm `definition_json`
  round-trips additive fields without a migration; add persistence/reopen
  compatibility tests and ensure old definitions read as unreserved.
- `crates/cellhv-core-api/src/lib.rs`: additive create/update schema parsing;
  keep `If-Match` behavior and stopped/next-boot semantics; reject non-default
  reservations when the rolling-upgrade fence is absent.
- `crates/chv-agent-core/src/spec.rs`: additive `VmSpec` fields and validation,
  tolerant of absent fields, strict on supplied values.
- `crates/chv-agent-core/src/legacy_core_adapter.rs`: translate reservations
  into `VmDefinition` for create and preserve them on update/resize
  adaptation; do not change stopped-only live refusal.
- `crates/cellhv-nodecache-migration/src/lib.rs`: preserve reservations in
  legacy-cache import/export; absent stays unreserved.
- `crates/chv-hypervisor-api/src/lib.rs`: extend `VmConfig` with optional
  reservation fields (or a reservation struct) without changing `VmInfo`
  observability semantics; add reservation-aware adapter data types needed by
  B4.2 later.
- `crates/chv-agent-runtime-ch/src/process.rs`:
  - `build_cpus_config`: emit `boot_vcpus = current vcpus`,
    `max_vcpus = max_vcpus.unwrap_or(vcpus)`; topology product follows the
    maximum capacity; unreserved payload bytes stay unchanged.
  - `build_vm_create_payload`: for a memory reservation emit explicit
    `hotplug_method = "Acpi"` and `hotplug_size = max_memory_bytes -
    memory_bytes`; never emit `hotplugged_size`; omit hotplug keys when
    unreserved.
  - `rewrite_persisted_compute_payload`: move only current
    `boot_vcpus`/`memory.size`, preserve `max_vcpus` and method, and recompute
    `hotplug_size = max_memory_bytes - new memory.size`; for unreserved VMs
    preserve the existing `max == boot` behavior.
  - respawn/restart rebuilds payload from the durable definition/persisted
    config with reservation intact; stopped update never shrinks reservation.
- `crates/chv-agent-runtime-ch/src/restore_marker.rs`: extend config
  normalization/validation to preserve and verify `max_vcpus`,
  `hotplug_method`, `hotplug_size`, ACPI/virtio-mem constraints, and
  snapshot-config equality with the persisted reservation. Unknown or
  inconsistent reservation fields fail closed; no snapshot may strip or
  downgrade capacity.
- Migration config construction in `core_runtime.rs` (only after P7-5/P7-6):
  carry reservation/method to destination config and fail closed on mismatch.
  Migration of reservation-bearing VMs is not advertised as supported by this
  slice; tests must at least prove the payload is carried or explicitly
  refused, never silently dropped.

**Tests:** validation bounds/overflow/zero/alignment; unknown-field rejection;
serde compatibility for pre-B4 definitions/specs; immutable reservation
rejection before journaling; exact unreserved payload golden bytes; reserved
CPU/memory payload shape; topology consistency; rewrite preserves reservation
and adjusts `hotplug_size`; restore-marker cross-field/snapshot tests;
NodeCache import/export; adapter parity. Validation commands: focused tests
for `cellhv-core-types`, `cellhv-core-operations`, `cellhv-core-store`,
`cellhv-core-api`, `chv-agent-core`, `cellhv-nodecache-migration`,
`chv-hypervisor-api`, and `chv-agent-runtime-ch`; clippy on the touched
packages. No UI/CLI/CP live enablement tests are added in this slice.

## 5. B4.2 - Core live execution behind a default-off gate

**Outcome:** On a qualified/test-enabled build, a running reserved VM can be
grown within its immutable reservation without downtime, with Core journaling
and truthful partial/ambiguous outcomes. Default behavior remains refusal.

**Gate model:** Add an internal default-false live-compute gate in Core
operation admission and runtime composition, and keep the existing CP/BFF
enablement false with no token advertised. The gate is checked at admission
before journaling where the request is a live change, re-checked by the
executor under the operation claim, and re-checked by the runtime under the
per-VM lifecycle lock. Missing/disabled gate, legacy authority, unreserved VM,
or missing host capability for the affected dimension returns typed
`Unsupported`/`FeatureDisabled` before any VMM call. `HostCapabilities` flags
remain false in production code and tests assert that.

**Core/proto/admission files:**

- `proto/controlplane/control-plane-node.proto`: additive
  `optional uint64 expected_generation = 7;` on `ResizeVmRequest` for live CAS
  per recorded ruling 3 (field numbers 4/5 are not repurposed and field 6 is
  already `desired_balloon_bytes`; this supersedes the earlier illustrative
  `expected_resource_version = 6`). No proto change is made in B4.1 itself.
  No change to
  `CoreOperationObservation` is required if durable progress is carried in
  operation events; any additive observation field must be requested/last and
  regenerated, never hand-edited in `gen/rust`.
- `crates/cellhv-core-operations/src/lib.rs`: keep `MutationCommand::UpdateVm`
  and `OperationKind::UpdateVm` as the authority operation (no second resize
  daemon/kind). Validation rejects reservation changes and requires CAS for a
  live update. Admission must not classify a same-desired update as
  `MetadataOnly` while an unresolved live-compute intent/progress marker
  exists; either refuse a new UpdateVm with the unresolved operation id or
  route only an explicit existing-operation retry through runtime convergence.
- `crates/cellhv-core-store/src/lib.rs`: derive/record progress using existing
  operation events and `append_operation_event` (no schema migration):
  e.g. an additive operation-scoped `operation.live_compute.*` event carrying
  dimension, target, observed value, and send/verified/partial/ambiguous phase.
  Store no secrets/host paths. Ensure reopen validation accepts these events
  and test exact replay/idempotency.
- `crates/cellhv-core-executor/src/lib.rs`: map live pre-send refusals to
  typed terminal/unsupported outcomes; keep post-send unknown/ambiguous
  outcomes non-terminal (`Running`/`InspectRequired`) with VM quarantine.
  Confirmed partial success must remain retryable or operator-inspectable
  without becoming a blind terminal failure; retries inspect progress and
  never repeat a confirmed dimension. Restart recovery must inspect rather than
  resend.
- `crates/chv-agent-core/src/agent_server.rs` / `legacy_core_adapter.rs`: for
  core-managed `ResizeVm`, use the additive expected resource version for
  CAS on live intent; legacy/absent authority continues to fail closed for
  live and preserves stopped/next-boot behavior. Do not route through the
  legacy direct `resize_vm` adapter effect.
- `crates/chv-agent-runtime-ch/src/core_runtime.rs`: admission/executor
  recheck gate and capability; obtain reservation from the journaled
  `VmDefinition`; refuse reservation mismatch, shrink, unaligned target,
  unreserved VM, or unsupported method before side effects; call the new
  adapter seam. No adapter call on `MetadataOnly` or replay.
- `crates/chv-hypervisor-api/src/lib.rs`: add an additive reservation-aware
  live compute method (or request/outcome types) with a default typed
  unsupported implementation so existing fakes fail closed.
- `crates/chv-agent-runtime-ch/src/process.rs`: implement the live method
  under the existing per-VM lifecycle lock:
  - inspect `vm.info` under the lock; require a running-like state appropriate
    for live resize, exact reservation match (`max_cpus == max_vcpus`,
    `memory_hotplug_method == acpi`, `hotplug_size ==
    max_memory_bytes - memory.size`), target growth-only within bounds, and
    aligned memory increments;
  - skip dimensions already observed at target (idempotent convergence);
  - apply changed dimensions in deterministic order **CPU then memory** using
    `PUT /api/v1/vm.resize` with only `desired_vcpus`/`desired_ram` for the
    changed dimension, through the post-send-unknown helper; no stop, pause,
    restart, respawn, or implicit reboot;
  - after each accepted request, observe `vm.info` for the resulting current
    value; a timeout/lost reply after send is `OutcomeUnknown` -> executor
    `Ambiguous`/`InspectRequired`, never a blind resend or success claim;
  - persist the observed current compute only after VMM confirmation, with
    the reservation fields preserved; a post-rename/readback failure is
    ambiguous/InspectRequired. On partial success, persist the confirmed
    current value before returning partial progress so a later respawn does
    not revert it;
  - never report guest online/utilization from host `vm.info`; the outcome is
    capacity exposed/granted only.

**Failure and operation-state semantics:**

- Pre-send deterministic refusal: no VMM side effect, no config write, typed
  failure.
- One dimension confirmed, next refused before send: durable progress event
  records confirmed dimension; operation is retryable/inspectable, not
  reported succeeded; retry skips the confirmed dimension.
- Post-send unknown: operation remains `Running`/`InspectRequired` with
  restart recovery requiring `vm.info` inspection; no automatic retry loop.
- A target that is already fully observed converges without a VMM call and
  records the no-op outcome.
- Desired definition stays authoritative; observed current compute and
  reservation are reported separately. No rollback across a live side effect;
  shrink requires an explicit stopped/next-boot update or operator action.

**Tests:** fake-adapter and runtime tests proving gate refusal before
journaling/side effects, CAS stale refusal before journaling, reservation
immutability/mismatch refusal, no implicit restart/stop/pause, CPU-then-memory
ordering, per-dimension skip/no-op, partial success progress and retry,
lost-response InspectRequired, post-VMM config-write ambiguity, restart
recovery inspection, replay never re-sends, exact `vm.info` parsing limits,
and unreserved/legacy behavior unchanged. No real live capability claim.

## 6. B4.3 - nested-KVM lab qualification

**Outcome:** Reviewed evidence against the pinned Cloud Hypervisor build and an
explicit guest matrix; no token or default flag changes until this passes.

**Required gates (record exact pinned VMM/guest/kernel versions and commands):**

- CPU: growth within `max_vcpus`, ceiling refusal, no-op/retry idempotence,
  guest enumeration/online (`/proc/cpuinfo`/`nproc`) on each named guest;
  topology stability for configured CPU topology.
- ACPI memory: growth within `max_memory_bytes`, guest online proof
  (`/proc/meminfo` and block online policy), alignment constraints, ACPI
  no-shrink refusal, and explicit failure when guest policy does not online
  (host success is not guest-online proof).
- Method/tuning compatibility: hugepages, shared/mergeable, prefault/reserve,
  NUMA/zone behavior as applicable; unsupported combinations fail closed at
  create.
- Failure paths: host memory pressure typed failure; partial CPU-then-memory
  failure; lost reply/inspection; no implicit restart; stop/start preserves
  current and reservation; snapshot/restore preserves or refuses on mismatch.
- Migration behavior: reservation-bearing migration is either proven to
  carry/validate the reservation on destination or explicitly refused; do not
  advertise migration support from this qualification alone.
- `virtio-mem`: not part of the initial ACPI qualification; only a separate
  evidence lane may add it.

Record evidence in a reviewed evidence artifact linked from the PR; do not
copy qualification claims across Cloud Hypervisor versions or guest variants.
No lab, KVM, or evidence claim is made by this plan.

## 7. B4.4 - tokens, default-off enablement, UI, CLI, docs

**Only after B4.3 evidence is reviewed.** All additions default false and
absent means refusal.

- Compatibility matrix `docs/specs/contracts/chv-cluster-compatibility-matrix-v1.md`:
  add `live-update-vcpus` and `live-update-memory` (optionally method-qualified
  `live-update-memory.acpi`), no legacy pair, exact-match durable report.
- Agent inventory `crates/chv-agent-core/src/inventory.rs`: advertise tokens
  only on qualified builds/runtime opt-in; default off. CP reuses
  `node_feature_capabilities` (migration `0107`, no new CP migration) and
  requires exact durable owning-node token report at admission and dispatch
  recheck; `FEATURE_UNAVAILABLE` before journaling when absent/empty/stale/
  malformed.
- CP/BFF enablement: add default-false internal gates alongside existing O2
  patterns in `crates/chv-controlplane-service/src/lifecycle.rs`,
  `orchestrator.rs`, `bff_mutations.rs`, and
  `crates/chv-webui-bff/src/mutations.rs`; refuse live requests before
  journaling unless authority is core-managed, CP gate and operator
  enablement are on, exact token report matches, reservation is valid, and
  CAS is present. Dispatch rechecks withdrawal.
- BFF/UI CAS: enforce `expected_generation` in the BFF resize transaction
  (`crates/chv-webui-bff/src/handlers/vms.rs`): live requires a positive
  observed generation matching `vm_desired_state.desired_generation`; stale
  returns 409; missing/zero/invalid fails closed. Pass the expected Core
  resource version through the proto field; do not reuse legacy generation
  fields. `ui/src/lib/webui/vm-hardware.ts` and compute dialogs/sections show
  current vs reserved max/method, keep the existing stopped-only message while
  tokens are absent, allow growth only when qualified, and never claim guest
  online/usage.
- Native API `crates/cellhv-core-api/src/lib.rs`: expose reservation fields,
  keep `If-Match` required for live updates, return typed 412/409/422/501
  outcomes; update `docs/specs/cellhv-core-native-api-v1.md` only with the
  implemented/qualified scope.
- CLI `cmd/chvctl/src/commands/vm.rs`: add reservation flags/create and live
  update only after tokens exist; require `--expected-generation` for live,
  refuse with no silent legacy fallback, and keep stopped behavior compatible.
- Flip `HostCapabilities.live_update_*` only on qualified builds/runtime and
  only then update `docs/specs/cellhv-core-journal-executor.md`,
  `docs/specs/contracts/chv-cluster-compatibility-matrix-v1.md`,
  `docs/specs/ops/mode-feature-matrix.md`,
  `docs/specs/ops/legacy-authority-retirement.md` row 7, and ADR-050
  references with linked evidence. Row 7 remains closed only for
  stopped/next-boot scope and states the live status truthfully.
- Proto/schema changes regenerate via workspace build; never hand-edit
  `gen/rust`.

## 8. Validation ladder and PR gates

For each implementation PR: start with targeted `cargo check -p ...`, tests,
and `cargo clippy -p ... --all-targets -- -D warnings`; then run the
repository-required full checks before completion: workspace build,
`cargo nextest run --workspace --no-fail-fast`, workspace doctests,
workspace clippy, UI build/tests where touched, and migration immutability
checks. Proto changes require workspace regeneration and consumer tests.
High-risk disclosure and linked verification evidence are required in every
implementation PR per `CONTRIBUTING.md` (authority, lifecycle serialization,
data-loss/ambiguity, and privilege/isolation review). Keep #1050 open/no-go;
do not claim B4.3/B4.4 from unit/fake-adapter tests alone.

## 9. Risks, rollback, and maintainer rulings

**Risks and rollback:**

- Reservation is a capacity ceiling, not host RAM guarantee; memory pressure
  may fail typed. Recorded ruling 5 charges reserved maxima by default;
  overcommit treatment remains a separate explicit decision after B4.2/B4.3
  evidence.
- Mixed-version agents can silently ignore unknown reservation fields unless
  the recorded B4.1 internal default-off support-report fence in §3 is
  implemented; this is a release-blocking risk.
- ACPI memory cannot shrink after extension; the initial path is growth-only.
  No automatic rollback across a VMM side effect.
- Config rewrite after VMM success is ambiguous on write/readback failure;
  never report success, require inspection.
- Same-desired no-op updates can mask an unresolved live failure if
  classification ignores durable progress; B4.2 admission tests must pin this.
- Snapshot/migration paths may strip reservation if normalization/equality
  checks are incomplete; fail closed and preserve or refuse.
- Downgrading binaries after reservation-bearing definitions exist may reject
  strict unknown fields; rollback is disabling gates/restoring backups, not
  silently stripping reservations. Feature gates and tokens default off allow
  disabling execution without changing desired definitions.

**Recorded maintainer decisions (2026-12-29):** the §9 rulings are recorded in
[`2026-12-29-wave9-maintainer-decisions.md`](2026-12-29-wave9-maintainer-decisions.md)
§2.1 and are summarized here as the governing disposition for later slices:

1. Strict reject explicit zero-headroom reservations and an explicit method
   with no reservation/headroom; canonical JSON uses lowercase method values
   (`acpi`, `virtio-mem`) and the CH payload uses PascalCase (`Acpi`,
   `VirtioMem`); omitted method with nonzero headroom canonicalizes to
   `acpi`; recognize but reject `virtio-mem` at create with typed unsupported
   error until separately qualified.
2. Internal default-off support-report fence with no public capability token,
   proving target support before journaling.
3. Additive `optional uint64 expected_generation = 7` on `ResizeVmRequest`
   (field 6 is already `desired_balloon_bytes`), mandatory for live
   B4.2/B4.4 and enforced when present for stopped compatibility; no proto
   change in B4.1.
4. Retryable existing operation with durable per-dimension progress; a
   same-desired no-op `UpdateVm` must not report converged while observed
   state differs; inspection/retry and idempotence preserved.
5. Admission/placement charges reserved maxima by default; overcommit is a
   separate explicit decision after B4.2/B4.3 evidence.
6. Snapshot/restore preserve reservations with strict normalization/equality
   refusal on mismatch; cross-host migration of reservation-bearing or
   pending-resize VMs fails closed before journaling until B4.3/B4.4
   qualification.
7. JSON/events-first with no migration slot now; only if implementation
   evidence proves a durable column necessary, stop, write a reviewed plan,
   reserve the then-next free slot, and pin the immutable migration.
