# B4.1 create-time reservations first-slice planning note (#1204)

**Status:** bounded planning note (2026-12-27), Wave 7 Lane L5. Planning and
documentation only. This note narrows the merged
[B4 live compute implementation plan](2026-12-24-1204-b4-live-compute-implementation-plan.md)
to the B4.1 create-time reservation slice defined by
[ADR-052](../specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md). It does
not implement, qualify, enable, advertise, or claim live CPU/memory updates.

**Recorded maintainer decisions (2026-12-29):** the §6 B4.1 rulings are
recorded in
[`2026-12-29-wave9-maintainer-decisions.md`](2026-12-29-wave9-maintainer-decisions.md)
(§2.1). This note remains planning only; implementation is still gated on a
separately reviewed bounded B4.1 implementation plan/branch.

**Baseline:** `origin/main@ed1205327ad6683d157ae39f886f2ec476786b3c`. Current
migration heads are Core `0019_inject_nmi_operation.sql` and CP
`0114_vm_hugepages.sql`; next free slots are Core `0020` and CP `0115`. No
migration slot is taken or reserved for B4.1 by this note.

**Authoritative inputs:** ADR-052; the
[B4 plan](2026-12-24-1204-b4-live-compute-implementation-plan.md); ADR-014
(additive proto/schema evolution); ADR-016 (Core sole authority); ADR-017
(evidence-backed hypervisor support); ADR-050 (core-managed/core-native only,
no legacy live feature); and the
[phase D migration re-home plan](2026-12-24-day2-phase-d-migration-rehome-plan.md)
for slot and immutability rules.

## 1. Scope, outcome, and non-claims

**B4.1 outcome (when a later implementation change is approved):** a VM can be
created with validated, immutable create-time CPU/memory reservation fields;
the durable desired definition, Cloud Hypervisor create payload, stopped/start/
respawn rewrite, snapshot/restore validation, and migration config construction
preserve or explicitly refuse them fail-closed. Existing unreserved VMs keep
their historical bytes and stopped/next-boot behavior.

**In scope for B4.1 planning and later bounded implementation:**

- additive reservation fields and validation in Core, agent spec, legacy spec
  adapter, NodeCache import/export, Core store/API, and hypervisor adapter data
  types;
- Cloud Hypervisor create payload emission, stopped/next-boot payload rewrite,
  and respawn/restart preservation;
- snapshot/restore config normalization and equality/preservation checks;
- migration config construction and destination validation carrying or
  refusing reservations;
- unit/integration test matrix and evidence gates listed in §7.

**Explicitly out of scope for B4.1:**

- B4.2 live `/vm.resize` execution, journaled live convergence, progress
  events, CAS enforcement, partial-failure state machines, or any live gate;
- B4.3 nested-KVM lab qualification or guest online proof;
- B4.4 capability tokens, flags, CP/BFF/operator enablement, native API
  live-update enablement, CLI live flags, Web UI reservation/live editing,
  migration advertisement, or documentation claims of support;
- reservation expansion after create, shrink support, virtio-mem support, host
  RAM backing/quota policy, release status, or `#1050` retirement row 7
  expansion.

**Current truth that remains pinned until the relevant later slice lands:**

- `HostCapabilities.live_update_vcpus` and
  `HostCapabilities.live_update_memory` remain `false`.
- No `live-update-vcpus` or `live-update-memory` token is advertised; absence
  is refusal.
- Running VMs needing a live compute change are refused with a typed
  unsupported error before any side effect and are never implicitly restarted.
- Stopped/next-boot compute convergence through Core `UpdateVm` remains
  unchanged for unreserved VMs, including Cloud Hypervisor payload bytes.
- Legacy authority mode receives no live compute capability or fallback, and
  the legacy direct `ProcessCloudHypervisorAdapter::resize_vm` path is not a
  supported live path.
- Retirement row 7 remains **Closed** only for stopped/next-boot compute
  updates; no live, qualification, snapshot/migration, host-RAM, or guest-online
  claim is made.

## 2. Baseline, migration position, and sequencing

The merged B4 plan recorded an older baseline (Core `0017` / CP `0107`). At
this Wave 7 baseline, Core is at `0019_inject_nmi_operation.sql` and CP is at
`0114_vm_hugepages.sql`; next free slots are Core `0020` and CP `0115`.
Wave 7 Lane L2 may reserve CP `0115` for snapshot lifecycle linkage, so any
future B4.1 migration need must use the then-next free CP slot after L2's
recorded outcome (CP `0116` if `0115` is used, otherwise `0115`); Core `0020`
only if proven necessary and explicitly reserved. No slot is claimed now.

**JSON/events-first position:** no schema migration is expected or planned for
B4.1 (or B4.2/B4.4 unless implementation evidence later proves JSON plus
events insufficient). The existing additive JSON carriers are:

- Core `vms.definition_json` (`VmDefinition` serialized JSON in
  `crates/cellhv-core-store`);
- agent/CP `vm_spec_json` and NodeCache importer/exporter JSON;
- persisted runtime `vm-config.json`, which is a Cloud Hypervisor payload
  rather than a new schema table;
- existing operation `events` for future B4.2 progress reporting, not a B4.1
  reservation carrier.

If a durable column ever becomes proven necessary, it must follow the B4 plan
slot rule: wait for the then-current migration outcome, add a new immutable
migration in the next reserved free slot, register it in
`crates/cellhv-core-store/src/lib.rs`, pin it in
`tests/fixtures/immutable-migrations.sha256`, and update the phase D migration
table. No historical migration or pinned hash may be edited.

B4.1 implementation will touch shared runtime files (`process.rs`,
`restore_marker.rs`, `core_runtime.rs`) and Core definition/API files. In Wave
7 those overlap Lane L2's snapshot/power work, so a future implementation must
rebase onto or coordinate with L2's landed outcome rather than stack on an
unreviewed tree. P7-5/P7-6 migration and destination-staging code is present at
this baseline; B4.1 migration work must account for that landed code and still
fail closed for reservation-bearing VMs until ruled and qualified.

## 3. Canonical data model and compatibility rules

Planning baseline from ADR-052 §1-§2 and B4 plan §3; the specific points still
recorded by maintainer decision on 2026-12-29 are summarized in §6.

Field model (additive to the Core compute definition / `ComputeSpec`, mirrored
through agent spec and adapter boundaries):

```text
compute:
  vcpus: 4                       # existing current/boot allocation
  memory_bytes: 4294967296       # existing current/boot allocation
  max_vcpus: 16                  # optional create-time vCPU ceiling
  max_memory_bytes: 17179869184  # optional create-time memory ceiling
  memory_hotplug_method: "acpi"  # optional "acpi" | "virtio-mem"
```

Canonical rules and compatibility invariants:

- **Absent means unreserved.** Missing reservation fields preserve pre-B4
  serialized bytes and behavior; they are not materialized on existing
  definitions or migrations. Effective `max_vcpus == vcpus` and effective
  `max_memory_bytes == memory_bytes`, with no hotplug payload keys. Existing
  definitions/rows without the fields read as unreserved and never acquire live
  headroom.
- **Wire names and spellings.** Domain/native JSON uses additive lowercase
  field names and values (`max_vcpus`, `max_memory_bytes`,
  `memory_hotplug_method`, `"acpi"`, `"virtio-mem"`) with strict
  unknown-field rejection at strict boundaries. Cloud Hypervisor payload
  mapping uses pinned Cloud Hypervisor spellings (`Acpi` / `VirtioMem`). No
  existing field number or wire spelling is reused. The 2026-12-29 ruling
  §6.1 confirms this exact casing model.
- **vCPU bounds.** `vcpus >= 1`, `max_vcpus >= vcpus`, and `max_vcpus` within
  the pinned architecture cap (8192 on x86_64 Linux KVM, 255 on other supported
  targets, matching existing persisted-payload/restore-marker bounds).
- **Memory bounds and arithmetic.** `memory_bytes >= 1`,
  `max_memory_bytes >= memory_bytes`, and `max_memory_bytes` within the
  reviewed CHV ceiling (initially the existing 1 TiB guard). All additions,
  differences, and reservation sizes use checked integer arithmetic and reject
  overflow; zero, negative, and out-of-range values are invalid.
- **Method/default coherence.** `memory_hotplug_method` is rejected when
  `max_memory_bytes == memory_bytes` (zero headroom), including explicit
  `"acpi"`; intent is never silently normalized into a reservation. When a
  nonzero memory reservation omits the method, the durable canonical form is
  explicit `acpi`. When no reservation exists, no method is configured. The
  canonical persisted form distinguishes "no reservation" from an explicit
  method rather than leaving an ambiguous absent-versus-ACPI state. The
  2026-12-29 ruling §6.1 strictly rejects explicit zero-headroom reservations
  and explicit methods with no reservation/headroom.
- **Method execution boundary.** Only `acpi` may be executable in B4.1-B4.3.
  `virtio-mem` is recognized as a distinct value but is not an implicit fallback
  and must be rejected with a typed unsupported/invalid refusal at every entry
  and execution boundary until separately qualified. The 2026-12-29 ruling
  §6.1 rejects `virtio-mem` at create with a typed unsupported error; do not
  store it parse-only or treat it as `acpi`.
- **Alignment/granularity.** Hotplug increments and reservation differences
  must satisfy the pinned Cloud Hypervisor plus guest-method granularity once
  laboratory/version evidence fixes the exact block size. The implementation
  must reject unaligned values rather than silently round; do not invent an
  alignment constant without the pinned version reference.
- **Topology coherence.** Configured explicit topology (and generated nested
  topology) must define CPU IDs consistently with the reservation ceiling and
  the maximum CPU capacity, not only the current boot count. A topology that
  cannot accommodate `max_vcpus` is rejected at create. Stopped/next-boot or
  future live changes may change current allocation within the ceiling but
  never silently redefine topology. Existing topology validation against
  current `vcpus` and payload rewrite assumptions need explicit
  reservation-aware handling without changing unreserved behavior.
- **Immutability after create.** Reservation fields are part of the VM
  definition, not an operation parameter. `UpdateVm` may change only current
  `vcpus`/`memory_bytes` within the immutable reservation and must reject any
  change to `max_vcpus`, `max_memory_bytes`, or `memory_hotplug_method` before
  journaling or side effects, alongside existing immutable fields. Raising a
  ceiling requires recreating the VM. The ADR-055 slice-2 hugepage policy
  exception does not authorize changing reservation bounds.
- **Tuning interactions not implied.** Hugepages (CP `0114` slice 2),
  shared/mergeable memory, prefault/reserve, NUMA/zones, balloon, snapshot
  memory-range sizing, and CPU topology/AMX interactions are not qualified by
  B4.1; they require explicit compatibility checks and B4.3 evidence. B4.1 must
  not advertise or fabricate support for unverified combinations.
- **Fail closed on inconsistent state.** A persisted payload/config whose
  reservation fields disagree with the durable definition, a snapshot whose
  normalized config differs, or a migration destination missing supported
  carriage must be refused rather than normalized into a different capacity or
  silently stripped.

## 4. Old-agent fencing without a public token

**Risk (release-blocking):** older agents deserialize `VmSpec` tolerantly
without rejecting unknown fields and would ignore non-default reservation
fields, creating an unreserved VM while Core believes a reservation exists.
B4.1 must not permit that silent drop.

The B4 plan §3 accepted two possible resolutions; no public capability token
may be added in B4.1:

1. keep non-default reservation creation behind an internal default-off
   capability/support-report fence that is never advertised and adds no public
   token, with Core/CP admission proving the target agent can carry reservations
   before journaling; or
2. keep the fields internal-only/unreachable outside qualified same-version
   lab tests until B4.4.

The recorded maintainer decision (ruling §6.2, 2026-12-29) selects (1): an
internal default-off support-report fence rather than a capability
advertisement. B4.1 must:

- refuse non-default reservation create/update before journaling and before any
  agent/VMM side effect when target support is not proven;
- never expose the fence as a compatibility-matrix or user-facing feature token
  and keep `live-update-vcpus` / `live-update-memory` absent;
- preserve or explicitly refuse reservation-bearing migration to a destination
  without proven support—never downgrade or drop the reservation;
- avoid inventing a proto/wire change in this planning lane; if a later approved
  fence requires an additive internal carrier, it must be separately reviewed
  under ADR-014 and regenerated through the workspace build.

## 5. B4.1 implementation surface and preservation/fail-closed behavior

When later approved, the bounded implementation surface is:

| Surface | Baseline hook / package | Required B4.1 behavior | Fail-closed rule |
|---|---|---|---|
| Core model | `crates/cellhv-core-types` (`ComputeSpec`, `RawComputeSpec`) | Add optional fields, checked validation, constants, legacy-absent serialization compatibility | Reject unknown fields, bad bounds, overflow, incoherent method/topology before acceptance |
| Operations / store / native API | `cellhv-core-operations`, `cellhv-core-store`, `cellhv-core-api` | Persist additive fields in `definition_json`; keep `UpdateVm` stopped/next-boot semantics and `If-Match`; enforce reservation immutability and the ruled old-agent fence before journaling | Refuse reservation changes, out-of-reservation targets, fence absence, and inconsistent stored definitions without journal/side effects |
| Agent spec / adapter / NodeCache | `chv-agent-core` (`spec.rs`, `legacy_core_adapter.rs`), `cellhv-nodecache-migration` | Tolerant of absent fields, strict on supplied values; translate create/update/resize without stripping reservations; preserve in import/export | Reject malformed/supplied-unsupported combinations; never guess or invent a reservation |
| Hypervisor adapter data | `chv-hypervisor-api` (`VmConfig` and additive types) | Carry optional reservation fields with absent defaults; leave `VmInfo` observability semantics and host capability flags unchanged | Existing fake/default adapter paths fail closed for unsupported operations |
| CH create payload | `chv-agent-runtime-ch/src/process.rs` (`build_cpus_config`, `build_vm_create_payload`) | Emit `boot_vcpus=vcpus`, `max_vcpus=max_vcpus.unwrap_or(vcpus)`; topology sized for ceiling; for reserved memory emit explicit `hotplug_method="Acpi"` and `hotplug_size=max_memory_bytes-memory_bytes`; never emit `hotplugged_size` on ACPI; omit hotplug keys for unreserved so bytes stay unchanged | Reject incoherent/unsupported reservation payload inputs before creating the VMM |
| Stopped update / rewrite / respawn | `process.rs` (`rewrite_persisted_compute_payload`, restart/start paths) | Move only current `boot_vcpus`/`memory.size` and adjust `hotplug_size` from the immutable ceiling; preserve `max_vcpus`/method/topology ceiling; respawn from durable definition preserves reservation even below ceiling; unreserved retains historical `max==boot` | Refuse to shrink or strip reservation, refuse inconsistent persisted config, and never silently repair capacity |
| Snapshot / restore | `chv-agent-runtime-ch/src/restore_marker.rs`, `core_runtime.rs` restore path | Extend strict allowlist normalization/equality checks for `max_vcpus`, `hotplug_method`, `hotplug_size`, ACPI/virtio-mem constraints, and persisted-reservation match; snapshot `memory-ranges` bound accounts reserved region; preserve or refuse on mismatch | Unknown/inconsistent/downgraded reservation or snapshot mismatch fails closed; never restore with different hotplug capacity |
| Migration config construction | `core_runtime.rs` source/destination `VmConfig` assembly and destination staging validation | Carry reservation/method to destination config and validate destination support/method; preserve in staged definition | Refuse reservation-bearing migration if unsupported/unproven or mismatched; never silently drop or downgrade |

Also keep these B4.1 boundaries explicit:

- **Stopped/next-boot compute updates:** unchanged for unreserved VMs; for a
  reserved VM, allowed only within the immutable ceiling, preserving the
  reservation and recomputing reserved headroom. No implicit live apply or
  restart.
- **No live execution:** B4.1 introduces no `/vm.resize` call, no live gate, no
  capability flag flip, and no change to running-VM typed refusal.
- **No advertised migration/snapshot capability:** carrying or refusing
  reservation-bearing snapshot/migration payloads in B4.1 is preservation
  plumbing, not a support claim. The recorded ruling 6 requires snapshot/restore
  to preserve reservations with strict normalization/equality refusal and
  cross-host migration of reservation-bearing or pending-resize VMs to fail
  closed before journaling until B4.3/B4.4 qualification; advertised support
  remains gated by B4.3/B4.4.

## 6. Recorded maintainer rulings (B4 plan §9)

The B4 plan §9 / B4.1 rulings were recorded by maintainers on 2026-12-29 in
[`2026-12-29-wave9-maintainer-decisions.md`](2026-12-29-wave9-maintainer-decisions.md)
§2.1. They govern the later bounded implementation; this note still implements
nothing.

| # | Recorded ruling | B4.1 impact / required before |
|---|---|---|
| 1 | Strict reject: reject an explicit zero-headroom reservation and an explicit method with no reservation/headroom. Canonical JSON uses lowercase method values (`acpi`, `virtio-mem`); the Cloud Hypervisor payload uses PascalCase (`Acpi`, `VirtioMem`). Omitted method with nonzero headroom canonicalizes to explicit `acpi`; omitted method on an unreserved VM is invalid. Recognize `virtio-mem` but reject it at create with a typed unsupported error until a separate qualification lane; do not silently store it or treat it as `acpi` | **Before B4.1 merge**: pins model/validation/parser tests |
| 2 | Internal default-off support-report fence: the agent reports internal reservation support and Core/CP prove target support before journaling. Do not add a public capability token or advertise reservation/live support in B4.1; refuse non-default reservation create/update before journaling when support is absent/unproven | **Before B4.1 merge**: release-blocking mixed-version safety fence |
| 3 | Additive `optional uint64 expected_generation = 7` on `ResizeVmRequest`; field 6 is already `desired_balloon_bytes`. Mandatory for live resize in B4.2/B4.4 and enforced when present for stopped compatibility; no proto change in B4.1 itself. Supersedes the B4 plan's earlier illustrative `expected_resource_version = 6` | Before B4.2/B4.4 live CAS work; no proto change in B4.1 |
| 4 | Retryable existing operation with durable per-dimension progress: the same operation tracks CPU and memory and retry converges only the remaining dimension. A same-desired no-op `UpdateVm` must not report converged while observed state differs; require inspection/retry and preserve idempotence | Before B4.2 execution/state-machine work |
| 5 | Charge reserved maxima by default: admission/placement accounts `max_vcpus` and `max_memory_bytes`; the reservation remains a ceiling, not a host-allocation guarantee. Any overcommit policy is a separate explicit decision after B4.2/B4.3 evidence | Before enablement/admission policy (B4.4), not resolved by B4.1 |
| 6 | Snapshot/restore preserve reservation fields with strict normalization/equality refusal on mismatch; cross-host migration of reservation-bearing or pending-resize VMs is refused before journaling until B4.3/B4.4 qualification proves destination capacity/method handling. Never silently strip or downgrade reservations | **Before B4.1 merge** for the preserve-versus-refuse contract; advertised support remains gated by B4.3/B4.4 |
| 7 | JSON/events-first with no slot now: use existing `definition_json`, `vm_spec_json`, runtime `vm-config.json`, and operation events; no Core or CP migration slot is reserved for B4.1. If implementation later proves a durable column necessary, stop, write a reviewed plan, reserve the then-next free slot, and pin the immutable migration | No slot taken now; current heads at this note's baseline remain subject to later lane reservations |

**Implementation triggers:** rulings 1, 2, and 6 unblock the merge-blocking B4.1
questions; rulings 3/4 are required before B4.2/B4.4 live execution; ruling 5 is
required before enablement/admission policy; ruling 7 applies only if
implementation evidence proves JSON/events insufficient. B4.1–B4.4 remain
separate gated slices.

## 7. Test matrix and evidence required before B4.2

B4.2 may start only after a reviewed B4.1 implementation lands with the
following automated evidence (tests/fakes are not live qualification) and the
recorded B4.1-affecting rulings are implemented and tested.

| Area | Required B4.1 focused tests |
|---|---|
| Model / validation | Absent fields serialize/deserialize byte-compatibly as unreserved; strict unknown-field rejection; `vcpus`/`memory_bytes` zero rejection; `max_*` lower-bound, arch-cap (8192 x86_64 KVM / 255 others), 1 TiB ceiling, checked overflow; zero-headroom explicit method rejection; omitted method with nonzero headroom canonicalizes to explicit `acpi`; method absent for unreserved; `virtio-mem` recognized but rejected at create with typed unsupported error until separately qualified; invalid topology/ceiling coherence |
| Core operations / store / API | `UpdateVm` reservation-field changes rejected before journaling/persistence; stopped current edit within ceiling accepted and over-ceiling rejected; `definition_json` round-trip/reopen with reservation; pre-B4 definition reads unreserved without migration; `If-Match` behavior preserved; old-agent fence refuses non-default reservation create/update before journal/side effect |
| Agent spec / adapter / NodeCache | Legacy spec tolerant when absent, strict when malformed/supplied unsupported; legacy create/update/resize adapter parity and reservation preservation (no stripping on update); NodeCache import/export preserves reservations and absent stays unreserved; hypervisor `VmConfig` defaults preserve unreserved behavior |
| CH create/rewrite/respawn | Exact golden bytes unchanged for unreserved CPU/memory/topology payload; reserved CPU emits `max_vcpus`/ceiling topology; reserved memory emits explicit `Acpi` and exact `hotplug_size`; never emits `hotplugged_size` on ACPI; stopped rewrite preserves reservation and recomputes `hotplug_size`; topology handling; restart/respawn preserves reservation while current is below ceiling; unreserved rewrite retains historical `max==boot` |
| Snapshot / restore | Strict normalize/equality preserves `max_vcpus`, `hotplug_method`, `hotplug_size`; snapshot config mismatch/inconsistent ACPI/virtio-mem/unknown field fails closed; snapshot memory-ranges bound includes reserved region safely with no overflow; restore never strips/downgrades reservation |
| Migration config | Source and destination `VmConfig` construction carries reservation/method; staged definition preserves fields; destination unsupported/mismatched reservation fails closed; reservation-bearing migration is carried or explicitly refused, never dropped |
| Non-claims / regression | `HostCapabilities.live_update_vcpus`/`live_update_memory` remain false; no tokens advertised; running live compute still typed unsupported before side effect and never implicitly restarted; legacy authority has no live feature; existing stopped/next-boot and snapshot/restore tests stay green; no UI/CLI/CP enablement tests claim a capability |

**Validation and evidence gates before B4.2:** targeted `cargo check`/tests and
`cargo clippy -p ... --all-targets -- -D warnings` for every touched package
(`cellhv-core-types`, `cellhv-core-operations`, `cellhv-core-store`,
`cellhv-core-api`, `chv-agent-core`, `cellhv-nodecache-migration`,
`chv-hypervisor-api`, `chv-agent-runtime-ch`), then repository-required full
checks (`cargo nextest run --workspace --no-fail-fast`,
`cargo test --workspace --doc`, workspace clippy/build, `make docs-check`/
`scripts/check-docs-links.py`), migration immutability checks and an explicit
statement that no migration slot was consumed (or the pinned migration if
implementation evidence proves one necessary), high-risk disclosure in the implementation
PR, and independent read-only review to `NO FINDINGS`. No B4.2 live gate or
token is enabled by B4.1 evidence, and no B4.3 qualification is claimed from
these tests.

## 8. Risks and follow-ups

- Mixed-version agents ignoring unknown fields remain a release-blocking risk
  until the recorded internal default-off support-report fence is implemented
  and tested.
- Topology validation currently follows current `vcpus` and payload rewrite
  currently forces `max_vcpus == boot_vcpus`; B4.1 must change these carefully
  without altering unreserved behavior.
- Exact memory hotplug alignment/granularity and guest-method policy must be
  pinned from the qualified Cloud Hypervisor version/evidence; B4.1 must not
  guess or round.
- Hugepages (CP `0114`), shared/mergeable memory, prefault/reserve, NUMA,
  balloon, and snapshot memory-range interactions remain unqualified and need
  explicit compatibility/fail-closed treatment and B4.3 coverage.
- Snapshot/migration paths can strip or downgrade reservation if normalization
  or equality checks are incomplete; preserve or refuse, never silently drop.
- Downgrading binaries after reservation-bearing definitions exist may hit
  strict unknown-field rejection; rollback is disabling gates/restoring
  backups, not stripping reservations.
- B4.1 work overlaps Wave 7 Lane L2's `restore_marker.rs`/`process.rs`/
  `core_runtime.rs` edits and must coordinate/rebase; no live or release claim
  follows from this planning note.
