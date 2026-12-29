# ADR-052 — Live VM CPU and Memory Hotplug Reservations and Update Model

## Status

**Proposed — 2026-12-22.** Design-only decision record for
[issue #1204](https://github.com/o3kio/chv/issues/1204) (work package B4).

This ADR defines the create-time reservation model and the future execution,
API, persistence, UX, and qualification boundaries for live VM CPU and memory
changes. It does **not** implement live resize, does not change any runtime or
product code, and does not claim any live capability. The current capability
truth remains:

- `live_update_vcpus = false` and `live_update_memory = false`;
- running VMs that need a live compute change are refused with a typed
  unsupported error before any side effect and are never implicitly restarted;
- the control plane and agent advertise no live CPU/memory resize feature
  token; and
- [retirement checklist row 7](../ops/legacy-authority-retirement.md) remains
  **Closed** only for stopped/next-boot compute updates, while explicitly
  recording that live CPU/memory resize is not implemented or advertised.

Relationship to existing decisions:

- **Uses** [ADR-016](016-evolve-chv-agent-into-cellhv-core.md): CellHV Core
  remains the sole desired-state, journal, and lifecycle authority; there is
  no second resize daemon, controller, or direct browser-to-VMM path.
- **Uses** [ADR-017](017-core-compatibility-invariants.md): Cloud Hypervisor
  is the Core 1.0 VMM and support claims must be evidence-backed. This ADR
  names the required nested-KVM lab gates but records no qualification.
- **Uses** [ADR-014](014-api-evolution.md): any proto or schema extension is
  additive and fields are never reused. No wire change is made here.
- **Uses** [ADR-050](050-retire-legacy-authority.md): new capability is
  core-managed/core-native work and must be fenced off the deprecated legacy
  authority path. This design creates no legacy live-resize feature.
- **Amends no ADR and supersedes no ADR.** Row 7's stopped/next-boot closure
  is unchanged.

## Context

### Current truthful state

Stopped and next-boot compute edits already exist through the compute-only
Core `UpdateVm` operation (`PATCH /v1/vms/{id}` natively, `ResizeVm` and
legacy desired-state generation ≥ 2 through Core routing). Stopped/non-running
VMs atomically persist and verify the next-boot config; running VMs already at
the target converge without a VMM side effect; running VMs needing a live
compute change fail typed `Unsupported` before any config write or hypervisor
call and are never implicitly restarted. Row 7 is closed for that scope.

That stopped/next-boot capability does not make running changes possible. The
present create path has no reservation surface:

- `ComputeSpec` contains only `vcpus` and `memory_bytes`.
- `build_cpus_config` in
  `crates/chv-agent-runtime-ch/src/process.rs` sets
  `boot_vcpus = max_vcpus = config.cpus`. Cloud Hypervisor therefore sees no
  additional CPU capacity to hotplug.
- The create payload sets base memory `size` (plus optional tuning fields
  when configured) and emits neither `hotplug_method` nor `hotplug_size`, so
  the VM has no reserved memory hotplug region.
- `rewrite_persisted_compute_payload` moves `boot_vcpus`, `max_vcpus`,
  topology `cores_per_die`, and `memory.size` together with the current
  compute; it has no reservation field to preserve.
- `VmInfo` already parses Cloud Hypervisor's `config/cpus/max_vcpus`,
  `config/memory/hotplug_method`, and `config/memory/hotplug_size`, and the
  runtime's live-update refusal already reports those observed values. Their
  presence is observability only and is not a capability claim.
- `HostCapabilities` exposes `live_update_vcpus` and `live_update_memory`,
  both defaulting to false and documented as remaining false until qualified.
  Agent inventory advertises no compute-resize feature token.
- The native API documents compute-only `PATCH /v1/vms/{id}` as executable
  for stopped/next-boot convergence and refusing running live changes.
- The Web UI enables compute editing only for quiescent desired/observed
  states and shows `Live CPU/memory change is not supported; stop the
  instance first` otherwise. Its `expected_generation` resize metadata is
  best-effort and currently ignored by the BFF.
- The legacy direct `resize_vm` compatibility path can call the
  Cloud Hypervisor `/vm.resize` endpoint, but core-managed routing is through
  Core and that compatibility path is not a supported or advertised live
  capability. It must not be used to claim or expose this feature.

Cloud Hypervisor offers host-side primitives, not a complete CHV contract:
`--cpus boot=<boot>,max=<max>` reserves vCPU capacity; `--memory
size=<size>,hotplug_method=acpi|virtio-mem,hotplug_size=<size>` reserves a
memory hotplug region (with `hotplugged_size` valid only for `virtio-mem` and
not usable with ACPI after extension); `/vm.resize` accepts
`desired_vcpus`/`desired_ram`. The hypervisor can only add CPU or memory
within capacity that was established when the VM was created or respawned.
Reservation is therefore a **create-time contract**, not something a running
VM can acquire retroactively.

### Why create-time reservation is required

Running live resize cannot be made safe by calling `/vm.resize` alone:

1. A VM created with `max_vcpus == boot_vcpus` has no vCPU slot to add, and a
   VM created without `hotplug_size` has no memory region to online. Changing
   the persisted config does not change the running VMM's reserved capacity.
2. The guest must have an ACPI CPU hotplug path (and, for memory, either ACPI
   memory hotplug or the virtio-mem driver) to enumerate and online the new
   resources. Host-side success without guest-visible resource changes would
   be a false claim.
3. A live resize must be journaled and serialized with lifecycle actions, must
   not silently restart the guest, and must preserve the reservation across
   stop/start, agent restart, migration, and snapshot/restore paths.

## Decision

### 1. Reservation model and method choice

Extend the VM's compute contract with create-time reservation fields:

```text
compute:
  vcpus: 4                       # current/boot allocation (existing field)
  memory_bytes: 4294967296       # current/boot allocation (existing field)
  max_vcpus: 16                  # optional; create-time ceiling for vCPUs
  max_memory_bytes: 17179869184  # optional; create-time ceiling for memory
  memory_hotplug_method: "acpi"  # optional; "acpi" or "virtio-mem"
```

The exact JSON casing, proto carrier, persistence encoding, and migration
mechanics follow the existing additive rules in ADR-014; the semantic fields
above are the decision. They are part of the VM definition, not an operation
parameter.

- **vCPU reservation.** `max_vcpus` establishes Cloud Hypervisor `--cpus
  boot=<vcpus>,max=<max_vcpus>`. A running target satisfies
  `1 <= target_vcpus <= max_vcpus`; it may never exceed the create-time
  ceiling. Initial qualification is **growth and no-op only** (see §9).
- **Memory reservation.** `max_memory_bytes` establishes the total
  guest-addressable ceiling. The base memory is `size=<memory_bytes>` and the
  reserved hotplug region is `hotplug_size=<max_memory_bytes -
  memory_bytes>`. The implementation MUST pass explicit, pinned values rather
  than rely on a hypervisor default. `hotplugged_size` is not used for the
  initial ACPI path.
- **Method choice — ACPI first.** The canonical initial method is **ACPI**
  (`hotplug_method=acpi`) for the first qualified rollout. It is Cloud
  Hypervisor's default memory hotplug method, requires no additional
  virtio-mem guest driver, and matches the initial growth-only model where
  once-extended ACPI memory cannot be reduced. Constraints: the guest kernel
  must support ACPI memory hotplug and actually online new blocks (some
  distributions require a `memhp_default_state=online`-style policy or udev
  handling); ACPI cannot shrink after extension; `hotplugged_size` is invalid
  with ACPI; and host/guest block alignment and hypervisor tuning combinations
  must be validated and lab-qualified.
- **virtio-mem is an explicit opt-in alternative, not an implicit fallback.**
  `memory_hotplug_method = "virtio-mem"` selects Cloud Hypervisor's
  `virtio-mem` device. It can offer different block granularity and future
  shrink/unplug semantics, but requires guest kernel `virtio_mem` support and
  online policy, and is not interchangeable with ACPI in a guest. It MUST NOT
  be selected silently when ACPI is unavailable, and it is not advertised
  until it has its own qualification evidence. A VM's method is immutable
  after create.
- **Reservation is a ceiling, not a host allocation guarantee.** Reserving
  `max_memory_bytes` does not preallocate or guarantee host RAM unless the
  existing hypervisor tuning (`prefault`/`reserve`) requests it. Host memory
  pressure or cgroup limits may fail a hotplug attempt; that failure must be
  typed and truthful, not converted into host overcommit or a guest crash
  claim.

#### Guest topology and ACPI expectations

- **CPU hotplug** presents reserved vCPU slots through the ACPI CPU hotplug
  path. The guest kernel must support CPU hotplug and online the new
  CPUs (for example through its CPU online/udev policy). `max_vcpus` and any
  configured topology are established at create/respawn so CPU IDs and the
  topology product remain stable; adding a vCPU never silently redefines the
  topology. A topology/ceiling combination that the pinned Cloud Hypervisor
  rejects is refused at create rather than repaired at resize time.
- **Memory hotplug** under ACPI presents memory hotplug blocks through ACPI;
  the guest must have ACPI memory hotplug support and a policy that onlines new
  blocks (Linux commonly needs `memhp_default_state=online` or equivalent
  udev handling). With `virtio-mem`, the guest must instead have the
  `virtio_mem` driver and online policy. Virtual addresses/PCI/DIMM exposure
  and block alignment are fixed by the pinned VMM/guest method.
- **Host observation is not guest online proof.** Runtime observation via
  `vm.info` proves the VMM granted the requested capacity; it does not prove
  the guest kernel onlined the CPUs/memory. The UI and documentation must say
  "exposed to the instance / guest must online" rather than claiming guest
  utilization. Nested-KVM qualification includes guest-side observation
  (`/proc/cpuinfo`/`nproc`, `/proc/meminfo`) using representative supported
  guests; an unsupported guest may accept the VMM resize but not use the
  resources, and that is not a host-side failure to retry or restart.

### 2. Defaults, compatibility, and immutability

Defaults when the new fields are omitted preserve today's behavior:

- `max_vcpus` omitted ⇒ effective reservation equals the create-time `vcpus`
  (no extra vCPU capacity).
- `max_memory_bytes` omitted ⇒ effective reservation equals the create-time
  `memory_bytes` (no memory hotplug region).
- `memory_hotplug_method` omitted ⇒ `acpi` only if `max_memory_bytes >
  memory_bytes`. When the memory reservation is zero, no method is configured;
  any explicit `memory_hotplug_method` value (including `"acpi"`) is rejected
  as invalid rather than silently normalized, so the caller's intent cannot be
  mistaken for a reservation. The canonical persisted form records whether a
  reservation exists rather than leaving an ambiguous absent-vs-acpi state.

Validation and bounds are enforced at every entry boundary (native API, Core
desired-state acceptance, legacy spec adapter, agent runtime, and CLI/BFF):

- `vcpus >= 1`, `max_vcpus >= vcpus`, and `max_vcpus` within the pinned
  Cloud Hypervisor/KVM architecture cap (8192 on x86_64 Linux KVM, 255 on the
  other supported targets, matching the existing persisted-payload
  normalization).
- `memory_bytes >= 1`, `max_memory_bytes >= memory_bytes`, and
  `max_memory_bytes` within the reviewed CHV ceiling (initially aligned with
  the existing 1 TiB UI/BFF guard). All sums/differences use checked integer
  arithmetic and reject overflow; zero, negative, and out-of-range values are
  invalid.
- Hotplug increments and the reservation difference must satisfy the pinned
  Cloud Hypervisor + guest method granularity. The exact block size is pinned
  by version and recorded by the qualification lane; the implementation
  rejects unaligned targets rather than silently rounding.
- If CPU topology is configured (for example the nested/AMX tuning path),
  topology and `max_vcpus` must be mutually consistent and define stable CPU
  IDs for hotplugged CPUs. A topology that cannot accommodate the reserved
  maximum is rejected at create time; topology must not move silently during
  a live resize.
- Reservation fields are **immutable after create**. `UpdateVm` may change
  only current `vcpus`/`memory_bytes` within the reservation and must reject
  attempts to change `max_vcpus`, `max_memory_bytes`, or
  `memory_hotplug_method` before journaling or side effects, just as it
  rejects changes to boot, topology, storage, network, or tuning. Raising a
  ceiling requires recreating the VM. The sole tuning exception is the
  ADR-055 slice-2 coherent hugepage policy pair
  (`memory_hugepages`/`memory_hugepage_size_bytes`), which may change only for
  a non-live `Created`/`Stopped`/`Failed` VM with no live VMM or in-flight
  lifecycle/migration/restore/snapshot operation and is refused
  `HUGE_PAGE_UPDATE_REQUIRES_STOPPED` in every live or transient state; it
  does not authorize changing reservation bounds.
- Existing definitions/rows without reservation fields are **unreserved**
  and remain compatible: stopped/next-boot compute edits continue to work as
  today, and a respawn builds the payload with `max == boot` and no hotplug
  region. They do not acquire live headroom. Running live edits for them
  remain typed unsupported/stopped-only. No migration invents a reservation
  for an old VM.

### 3. API, proto, and configuration direction

- **Core definition and native API.** Add the optional reservation fields to
  the Core compute definition (strict unknown-field rejection remains) and
  expose them on VM inspection/create/update schemas. `PATCH /v1/vms/{id}`
  remains compute-only and continues to require `If-Match` with the exact
  quoted positive resource version; it must also require the caller's target
  to be within the immutable reservation. A stale version is HTTP 412 before
  journaling.
- **gRPC/proto direction.** `CreateVmRequest`/`VmMutationSpec.vm_spec_json`
  already carries JSON, so the create-time fields can be additive there.
  `ResizeVmRequest` keeps `desired_vcpus` and `desired_memory_bytes`; add an
  additive expected-generation/resource-version field for CAS instead of
  repurposing existing fields. All proto changes are additive per ADR-014 and
  regenerate through the workspace build; no field numbers are reused.
- **BFF/UI CAS.** The existing resize contract's best-effort
  `expected_generation` must become the enforced CAS input for live updates:
  the UI obtains the observed positive desired generation, sends it, and
  fails closed when it is missing/zero/invalid; stale conflicts surface as
  409 and require refresh. Stopped/next-boot compatibility can keep its
  documented compatibility path until the live gate lands, but a live update
  must never be admitted without CAS.
- **Agent/config surface.** The legacy spec adapter and agent runtime parse
  the same additive fields and translate them to the Cloud Hypervisor create
  payload without changing unrelated fields. This is core-managed/core-native
  work only (ADR-050); legacy mode advertises no live resize capability and
  receives no new live feature.

### 4. Persistence, desired generation, and CAS

- Reservation fields are persisted as part of the durable VM desired
  definition (additive Core migration/encoding per ADR-014; no existing
  migration is edited). Projection and NodeCache import/export preserve the
  fields and monotonic desired generation. A definition missing the fields
  is read as unreserved, never guessed as hotplug-capable.
- `UpdateVm` remains the operation kind and keeps its existing idempotency,
  replay, expected-version CAS, observed-power preservation, and immutable
  field checks. Acceptance records the desired compute and reserved bounds
  atomically with the version bump and journal event, and performs no
  external side effect. A single accepted update represents the target for
  both current allocation and future convergence; the reservation itself is
  not bumped by an update.
- Runtime convergence must distinguish **desired** (accepted target) from
  **observed/current** (what Cloud Hypervisor and the guest actually report).
  Projection must expose both without overwriting reservation metadata, and
  retries/replays must not create a second operation or re-apply an already
  observed dimension.

### 5. Running live update flow (Core journal/executor/runtime)

When live update is eventually implemented behind the gates in §9, the flow
is:

1. **Request and admission.** A caller submits the compute-only update with
   CAS. Preflight refuses before journaling when a live change is required
   and the feature token, CP allowance, operator enablement, or host
   capability (`live_update_vcpus`/`live_update_memory` for the affected
   dimension) is absent, returning typed unsupported/feature-unavailable.
   The agent's Core acceptance and executor re-check capability and
   reservation under authority; a race with power state is resolved by the
   executor, not by assuming a stale observation.
2. **Execution claim and serialization.** The Core journal executor acquires
   the single operation claim and the per-VM lifecycle serialization. No live
   VMM call occurs on replay or without an acquired claim.
3. **Runtime preconditions.** The runtime inspects `vm.info` and verifies the
   VMM is running/paused as appropriate, the observed current compute is a
   valid starting point, the VM's configured `max_cpus`, hotplug method, and
   `hotplug_size` match the persisted reservation, and the target is within
   that reservation and aligned. An unreserved VM, a reservation mismatch, an
   unsupported shrink, a stopped VMM, or an unavailable method fails typed
   **before** any `/vm.resize` call. There is no implicit restart or respawn.
4. **Apply and observe.** For each changed dimension (deterministic order,
   CPU then memory), the runtime sends the Cloud Hypervisor resize request
   and observes `vm.info` for the resulting current allocation. Dimensions
   that already equal the target return the existing converged/no-op outcome.
   On confirmed success, the runtime atomically rewrites and readback-verifies
   the persisted `vm-config.json` current values while preserving reservation
   fields, then returns a typed live-applied outcome. A rewrite/readback
   failure after VMM success is ambiguous and must be inspected, not reported
   as success.
5. **Failure, partial success, and convergence.** Desired state remains
   authoritative. If one dimension succeeded and the next failed, the
   journal records the observed progress; a retry converges the remaining
   dimension idempotently without repeating the confirmed one. There is no
   automatic rollback across a VMM side effect: shrinking down may be
   unsupported (especially with ACPI memory), and rolling back requires an
   explicit stopped/next-boot update or explicit operator action. A lost
   reply after send is `OutcomeUnknown`/`InspectRequired`: the executor does
   not blindly resend or claim success; inspection observes `vm.info` and
   either records convergence or surfaces the partial state for retry/stop.
   A failed live request never restarts the VM.
6. **Stopped/next-boot fallback.** If live execution is unavailable or
   fails, the operator may explicitly stop the VM and allow the persisted
   desired compute to apply on next boot. The stop is an explicit lifecycle
   action, not an implicit part of resize. For unreserved VMs, only this
   stopped/next-boot path exists.

### 6. Restart, migration, snapshot/restore, and projection

- **Respawn/restart.** Every VM start/respawn rebuilds the Cloud Hypervisor
  payload from the persisted definition, preserving `max_vcpus`, hotplug
  method, and `hotplug_size` even when the current allocation is below the
  ceiling. Stopped compute rewrites adjust only current `boot_vcpus`/
  `memory.size` (and topology within the declared reservation), never
  shrinking the explicit reservation. For unreserved legacy definitions, the
  historical `max == boot` behavior is retained.
- **Payload normalization and restore.** Any persisted-payload normalization
  or restore-marker allowlist (including the Cloud Hypervisor v53 config
  cross-check) must understand and preserve the new fields and fail closed on
  unrecognized or inconsistent values. Snapshot/restore must not strip a
  reservation or silently restore a VM with different hotplug capacity.
- **Migration.** Migration config construction must carry the reservation and
  method to the destination, and destination capability/method support must
  be checked. Migration of reservation-bearing or pending-resize VMs is not
  advertised until nested-KVM evidence covers it; unsupported combinations
  fail closed rather than losing reservation or downgrading the host payload.
- **Projection/UI data.** Projection reports current compute, reserved
  maximum, method, observed generation, and pending/resize outcome separately.
  It must never display reserved capacity as already allocated guest memory
  or CPUs.

### 7. Security and isolation limits

- Live compute updates remain fully inside CellHV Core authority: browser and
  CP never talk to Cloud Hypervisor directly, all mutations are authorized,
  CAS-checked, journaled, and serialized with lifecycle effects, and the
  legacy authority path is frozen out of this new feature.
- No reservation field can alter identity, boot, devices, storage, network,
  cloud-init, hypervisor tuning, vsock, or requested power state through an
  update. Inputs are bounded and overflow-checked; no unbounded memory/vCPU
  allocation request can be accepted.
- Hotplugged memory and CPUs remain subject to the same host cgroup, memory
  policy, VMM sandbox (seccomp/landlock), and tenant isolation as boot
  resources. A reservation is not a scheduling quota bypass and is not a
  promise of host-backed capacity.
- Errors and audit events expose typed reasons, target values, and outcome
  without leaking host paths or secrets; partial/ambiguous states require
  inspection rather than silent retry loops.

### 8. UX wording and truthfulness

The UI must distinguish **current allocation** from **reserved maximum** and
must not overclaim availability:

- Show current `vcpus`/`memory_bytes`, reserved `max_vcpus`/
  `max_memory_bytes`, and memory hotplug method as separate fields. A VM
  without a reservation shows "No live-resize reservation (stopped changes
  only)" rather than an implied ceiling.
- Creation may offer an explicit optional reservation (defaulting to "none /
  equal to current"); the form shows the effective ceiling and method and
  warns that reserved capacity is not preallocated host memory.
- While the qualified capability is absent (today and until rollout gates
  pass), editing remains quiescent-only and the existing message
  `Live CPU/memory change is not supported; stop the instance first` stays
  truthful. The UI must gate on the capability flags/tokens, not merely on
  the presence of `max_*` fields in the binary.
- Once qualified, enabled/disabled states must give specific reasons:
  - stopped/created: allow next-boot current edits (within an explicit
    reservation; legacy unreserved behavior remains as today) and label them
    as next-boot changes;
  - running with reservation and qualified capability: allow supported
    growth within the ceiling;
  - running without reservation: disabled with the explicit
    no-reservation/stopped-only reason;
  - at/above the ceiling or unaligned: validation error naming the reserved
    maximum/required granularity;
  - shrink while only growth is qualified: disabled with "stop the instance
    to reduce resources" (or the method-specific reason);
  - capability/token disabled or legacy authority: unsupported/disabled
    reason, never a live control.
- After a VMM-level live apply, show the capacity as granted/exposed and note
  that the guest must online it; do not claim guest usage or `MemTotal` change
  from host state alone.
- Live edits require observed `expected_generation`; missing/zero/invalid
  generation fails closed in the client, and a stale 409 refresh conflict is
  shown as a conflict, not auto-retried. Typed server rejections
  (unsupported, exceeds-reservation, unreserved, unaligned, stale-generation,
  precondition/ambiguous) are surfaced with their reason. No success is shown
  until the runtime observes the target; partial/ambiguous results show
  current vs desired and require explicit retry or stop.

### 9. Qualification and rollout gates

This ADR authorizes no implementation beyond the design review. Implementation
must proceed in separate reviewed changes/phases, each with its own evidence:

- **Phase B4.1 — schema and create reservation substrate.** Add fields,
  validation/defaults, additive persistence/import compatibility, Cloud
  Hypervisor payload emission, stopped/next-boot preservation, and
  snapshot/migration payload round-trip checks. No capability flag or token
  changes; existing unreserved behavior and row 7 stopped/next-boot semantics
  remain pinned by tests.
- **Phase B4.2 — Core live execution behind a default-off internal gate.**
  Extend Core/runtime update convergence with capability/reservation
  preconditions, per-dimension observation and partial-failure handling,
  CAS-required live admission, and typed fail-closed behavior; fake-adapter
  tests prove no implicit restart and no side effect on replay/refusal.
- **Phase B4.3 — nested-KVM lab qualification.** Record evidence against the
  pinned Cloud Hypervisor version with an explicit guest matrix: CPU hotplug
  enumeration/online, ACPI memory hotplug online (and virtio-mem separately
  if proposed), growth within reservation, no-op/retry idempotence, partial
  failure and lost-reply inspection, host memory-pressure failure, stop/start
  preservation, and snapshot/restore/migration behavior. No qualification
  claim transfers across releases or guest variants.
- **Phase B4.4 — capability tokens, default-off enablement, UI, docs.** Only
  after evidence: add additive compatibility-matrix feature tokens (proposed
  names `live-update-vcpus` and `live-update-memory`, optionally
  method-qualified sub-tokens such as `live-update-memory.acpi` /
  `live-update-memory.virtio-mem`; defaults false and absence is refusal),
  wire operator enablement in the CP/BFF, flip `live_update_vcpus`/
  `live_update_memory` only on qualified Core agent builds, and ship the
  truthful UI wording. The compatibility-matrix negotiation rules
  (agent ∩ CP allowance ∩ operator enablement, refusal before journaling)
  apply. Update
  [native API](../cellhv-core-native-api-v1.md),
  [journal executor](../cellhv-core-journal-executor.md),
  [compatibility matrix](../contracts/chv-cluster-compatibility-matrix-v1.md),
  [mode matrix](../ops/mode-feature-matrix.md),
  [legacy retirement row 7](../ops/legacy-authority-retirement.md), and
  [ADR-050](050-retire-legacy-authority.md) only with the evidence that
  supports each statement. Row 7 stays closed for stopped/next-boot scope;
  live status is updated truthfully only when implemented and qualified.

### 10. Open questions and risks

- Exact hotplug block granularity, CPU topology constraints (especially
  configured/nested topology and vCPU IDs), and guest online policy for each
  supported Linux/other guest must be pinned by lab evidence; Windows/BSD or
  minimal guests are not assumed.
- Interaction of memory hotplug reservation with hugepages, shared/mergeable
  memory, prefault/reserve, NUMA/memory zones, and memory snapshots requires
  explicit Cloud Hypervisor compatibility checks and qualification.
- Immutability of the reservation after create is intentionally conservative;
  if operators need stopped-time reservation expansion, that would require a
  separate decision because it changes the create-time contract.
- Growth-only initial semantics may be revisited for CPU/virtio-mem unplug
  once guest shrink behavior is proven; until then shrink is stopped-only.
- The gRPC/BFF CAS field addition and backward-compatible enforcement rollout
  need review against ADR-014 and existing legacy clients.
- Host capacity admission/overcommit accounting for reserved-but-unused
  ceilings: the 2026-12-29 ruling
  ([decision record](../../plans/2026-12-29-wave9-maintainer-decisions.md) §2.1)
  charges reserved maxima by default; any overcommit policy remains a separate
  explicit decision after B4.2/B4.3 evidence, and this ADR only forbids claiming
  guaranteed backing.
- Migration/snapshot support for pending-resize or reservation-bearing VMs:
  the 2026-12-29 ruling requires snapshot/restore preservation with strict
  validation and cross-host migration fail-closed before journaling until
  B4.3/B4.4 qualification; advertised support still needs explicit lab coverage
  before being claimed.

## Consequences

### Positive

- Live CPU/memory growth has a clear, safe prerequisite: explicit create-time
  reservation and guest method, validated before boot.
- Existing VMs without reservations remain compatible and honestly
  stopped-only; no silent restart or fabricated capacity is introduced.
- The design keeps one Core authority, additive contracts, CAS-safe desired
  state, and fail-closed behavior if qualification is absent.

### Negative and risks

- VMs created without reservation cannot gain live headroom without
  recreation; operators must opt in at create time.
- ACPI-first limits the initial feature to growth and requires guest support;
  virtio-mem adds a second qualified guest path later.
- Reservation makes host capacity accounting more nuanced and cannot promise
  that reserved memory will be available at hotplug time.
- Until Phase B4.3/B4.4 pass, the feature remains unimplemented and
  unadvertised; no timeline-derived support claim is made.

## Related documents

- [Legacy authority retirement inventory and row 7](../ops/legacy-authority-retirement.md)
- [ADR-050: Retire the Legacy Lifecycle Authority Mode](050-retire-legacy-authority.md)
- [CellHV Core native local API v1](../cellhv-core-native-api-v1.md)
- [CellHV Core journal executor](../cellhv-core-journal-executor.md)
- [CellHV Core operation model](../cellhv-core-operation-model.md)
- [Cluster compatibility matrix v1](../contracts/chv-cluster-compatibility-matrix-v1.md)
- [Mode feature matrix](../ops/mode-feature-matrix.md)
- [Cloud Hypervisor reference](../ops/cloud-hypervisor-reference.md)
- [ADR-017: Core Compatibility Invariants](017-core-compatibility-invariants.md)
- [ADR-014: API Evolution and Compatibility](014-api-evolution.md)
