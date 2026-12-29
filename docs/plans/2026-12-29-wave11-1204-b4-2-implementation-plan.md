# Wave 11 B4.2 live compute update implementation plan (#1204)

**Status:** bounded implementation plan (2026-12-29), docs-only. This plan is
the separately reviewed planning gate for the B4.2 slice of
[ADR-052](../specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md). It does
not implement, enable, advertise, qualify, or claim live CPU/memory updates.
No production code, proto field, generated code, migration, capability token,
or qualification evidence is changed by this document.

**Baseline:** branch `docs/1204-b4-2-implementation-plan` at
`origin/main@04b2275e`. B4.1 create-time reservations merged via `#1364`
(merge `e3447da2`), following the reviewed
[Wave 10 B4.1 plan](2026-12-29-wave10-1204-b4-1-implementation-plan.md).
Committed migration heads observed at this baseline are Core
`0020_iso_media_boot_order_operations.sql` and CP
`0116_vm_iso_media_boot_order.sql`; re-check the heads at implementation time.
**No Core or CP migration slot is reserved or consumed by B4.2.**

**Authoritative inputs:**

- [ADR-052](../specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md)
  (reservations, live execution, persistence, migration, and rollout gates)
- [B4 live compute implementation plan](2026-12-24-1204-b4-live-compute-implementation-plan.md)
  §5 (B4.2 outline) and §8-§9
- [B4.1 create-time reservations planning note](2026-12-27-1204-b4-1-create-time-reservations-planning-note.md)
- [Wave 10 B4.1 implementation plan](2026-12-29-wave10-1204-b4-1-implementation-plan.md)
- [Wave 9 maintainer decisions](2026-12-29-wave9-maintainer-decisions.md) §2.1
  (rulings 1-7, especially 3/4/6/7) and §6
- `CONTRIBUTING.md` high-risk change disclosure rules
- ADR-014 (additive proto/API evolution), ADR-016 (Core sole authority),
  ADR-017 (evidence-backed hypervisor support), ADR-050 (core-managed /
  core-native only, no legacy live feature)

## 1. Scope, outcome, and explicit non-goals

**B4.2 outcome when independently implemented:** behind a default-off internal
gate, a running VM created with a validated B4.1 reservation can converge a
growth-only `UpdateVm` live within its immutable reservation through Core
authority, with additive CAS, durable per-dimension progress events, truthful
partial/ambiguous handling, and fail-closed old-agent, pending-resize, and
migration behavior. Default production behavior remains the existing typed
refusal for running live compute changes.

### In scope (bounded implementation surface)

- Extend existing Core `UpdateVm` authority operation and execution
  convergence; no new operation kind, daemon, controller, or browser-to-VMM
  path.
- Internal default-false live-compute gates at Core admission, executor claim,
  and runtime per-VM lifecycle lock; check before journaling/side effects and
  re-check under authority.
- Additive `optional uint64 expected_generation = 7` on proto
  `ResizeVmRequest`, CAS validation, and core-managed resize-to-`UpdateVm`
  routing without repurposing existing fields or legacy generations.
- Old-agent/support proof: require the B4.1 reservation support fence plus
  internal default-false B4.2 live-execution support proof; no public token.
- Durable operation-scoped per-dimension progress events over the existing
  `events` table (`cpu`/`memory`; `send`/`verified`/`partial`/`ambiguous`) with
  idempotent reopen/replay and no secrets/host paths.
- Same-desired no-op inspection/retry semantics: never report convergence while
  observed state differs or unresolved live progress exists.
- Reservation-aware live adapter seam and `/vm.resize` execution only behind
  all gates, with CPU-then-memory ordering, idempotent skip, post-send
  ambiguity, persisted-config readback, and no implicit restart/stop/resume.
- B4.1 migration fail-closed behavior preserved and aligned with B4.2 durable
  pending-resize markers.
- Focused hermetic tests and documentation/contract notes limited to this
  internal, default-off slice.

### Explicit non-goals and non-claims

- **No B4.3 qualification claim:** fake-adapter, mock, or unit/integration
  tests are not nested-KVM, guest-online, memory-pressure, or migration
  qualification. No guest `/proc` online proof is claimed.
- **No B4.4 enablement:** no capability token (`live-update-vcpus`,
  `live-update-memory`, method sub-tokens), no `HostCapabilities` flag flip
  (`live_update_vcpus` / `live_update_memory` remain `false` in production),
  no compatibility-matrix or feature-matrix advertisement, no CP/BFF operator
  enablement, no UI/CLI live controls, no release-support claim.
- **No shrink, no virtio-mem execution:** initial live semantics are
  growth-only within the immutable reservation for explicit ACPI memory;
  shrink remains stopped/next-boot only; `virtio-mem` stays typed unsupported.
- **No reservation changes:** `max_vcpus`, `max_memory_bytes`, and
  `memory_hotplug_method` remain immutable; no reservation expansion, ceiling
  override, overcommit policy, or host-RAM guarantee.
- **No migration/snapshot support claim:** cross-host migration of
  reservation-bearing or pending-resize VMs remains refused fail-closed before
  journaling; snapshot/restore keeps B4.1 preserve-or-refuse behavior.
- **No implicit lifecycle side effect:** no automatic stop, pause, resume,
  restart, respawn, reboot, or rebuild; no blind resend or automatic retry
  loop; no rollback across a VMM side effect.
- **No legacy live feature:** legacy authority mode and the legacy direct
  `ProcessCloudHypervisorAdapter::resize_vm` path remain non-live and receive
  no fallback; the new path never reuses that adapter method.
- **No new operation kind or second authority:** `OperationKind::UpdateVm` /
  `MutationCommand::UpdateVm` remains the single authority operation.
- **No migration slot:** B4.2 is JSON/events-first. Do not add or edit a Core
  or CP migration. If implementation proves a durable column is necessary,
  stop, write a reviewed plan, reserve the then-next free slot after re-checking
  migration heads, pin the immutable migration, and update the phase D
  migration table before use.
- **No production qualification, support-table, or issue-closure claim:** this
  plan does not close `#1204`, expand retirement row 7, or claim B4.2 code
  exists.

## 2. Authority, gates, CAS, and compatibility fences

### 2.1 Single authority operation and gate layers

`UpdateVm` remains the durable desired-state authority operation. A live
running change is a `ComputeChanged` convergence case, not a separate
operation kind. Gates are all default false in production and fail closed:

1. **Core admission gate (process-local, default false):** checked in Core
   `cellhv-core-operations` before journaling a live compute update. A missing
   gate, legacy authority, unreserved VM, immutable reservation mismatch,
   unsupported method, shrink, out-of-reservation target, missing CAS, or
   unproven target support returns typed `Unsupported` / `FeatureDisabled` /
   `Precondition` before any operation row, event, definition, or agent/VMM
   side effect.
2. **Executor re-check:** under the operation claim and per-VM lifecycle
   serialization, re-check the gate and capability before dispatch. Replay or
   restart recovery never dispatches a live VMM call without a claim.
3. **Runtime re-check:** under the existing per-VM lifecycle lock, re-check
   gate, policy configuration, durable reservation, and live observed state.
   A power-state race is resolved by runtime inspection, not a stale
   observation; refuse before `/vm.resize` on any non-running/unsupported
   state.

CP/BFF operator enablement remains absent/disabled in B4.2. Production
`HostCapabilities.live_update_vcpus` and `live_update_memory` remain `false`
and tests must pin that no public token or capability advertisement appears.

### 2.2 Old-agent and mixed-version support gate

B4.1's internal `NodeInventory.compute_reservation_support = 22` fence remains
required for reservation-bearing definitions. B4.2 adds a **separate internal
default-false live-execution support proof**: the running Agent/Core runtime
composition reports that it actually implements the gated live seam, durable
progress, and CAS handling. If an additive internal carrier is needed across
the agent/CP boundary, use an additive internal boolean field at the next free
internal field number after `22` on `NodeInventory` (subject to ADR-014 review
and workspace regeneration), never a public capability token. Core proves local
runtime support through a process-local default-false report; tests/fakes
default false unless explicitly enabled.

Refusal rules:

- Non-default reserved spec still requires `compute_reservation_support`; a
  live update additionally requires the B4.2 support proof and gate.
- Absent/false/stale proof, downgraded agent, or restarted CP with no fresh
  positive report is **unproven** and refuses typed before journaling/dispatch
  with no spec sent to an older agent and no VMM/config side effect.
- An older agent must never receive a live-intent request that it could ignore
  or misinterpret; both Core admission and runtime re-check the fence.
- The proof is not advertised in `ServiceVersions.feature_capabilities`,
  compatibility docs, BFF/API capabilities, or UI.

### 2.3 Additive `ResizeVmRequest` CAS

- Add `optional uint64 expected_generation = 7;` on proto
  `ResizeVmRequest` (field 6 is already `desired_balloon_bytes`; do not reuse
  or repurpose fields 4/5/6 or legacy generation fields). Regenerate through
  the workspace build; never hand-edit `gen/rust`.
- Live compute resize requires a positive, signed-64-bit-safe
  `expected_generation` that matches the Core resource version observed before
  acceptance. Missing/zero/invalid fails closed; stale returns a typed stale
  precondition before journaling (BFF/HTTP 409 mapping is B4.4).
- When present, the field is also enforced for the stopped/next-boot
  compatibility path; absent preserves existing stopped behavior until B4.4.
- Core-managed `ResizeVm` routing translates to `UpdateVm` with the expected
  Core version; legacy/absent authority remains fail-closed for live and
  preserves stopped behavior. Do not route through
  `ProcessCloudHypervisorAdapter::resize_vm`.
- Native Core API `PATCH /v1/vms/{id}` continues to require `If-Match` with
  the exact quoted positive resource version; live changes additionally
  require the internal gate/support proof and CAS semantics.

## 3. Durable per-dimension progress and operation semantics

### 3.1 Durable progress events (no migration)

Use existing Core operation events via `append_operation_event`; no new table
or column. Operation-scoped additive events of kind
`operation.live_compute.progress` carry only typed, bounded, non-secret data:

```json
{
  "schema_version": 1,
  "dimension": "cpu",
  "phase": "send",
  "target": 8,
  "observed": 4,
  "attempt": 1
}
```

- `dimension`: exactly `cpu` or `memory`.
- `phase`: exactly `send`, `verified`, `partial`, or `ambiguous`.
  - `send`: durable pre-send intent for the dimension before the VMM request.
  - `verified`: post-send `vm.info` and persisted-config readback confirm the
    target for that dimension.
  - `partial`: at least one dimension is confirmed while the overall operation
    is not complete (for example CPU verified, memory refused before send or
    still pending). Non-terminal and retryable/inspectable.
  - `ambiguous`: post-send timeout/lost reply or post-VMM config-write/readback
    failure; non-terminal and inspect-required.
- Optional fields may include typed error code and bounded sanitized reason;
  never include secrets, credentials, environment values, tokens, raw host
  paths, raw hypervisor stderr, or unbounded free text.
- `target`/`observed` carry numeric compute values (vCPUs or bytes as
  applicable); reject malformed/unknown payloads on reopen/replay.
- Event IDs are deterministic per operation/dimension/phase/target/attempt (or
  an equivalent idempotency key) so replay/retry cannot append duplicate state
  or conflict silently. Conflicting reuse fails closed.
- Latest valid state per dimension is authoritative for retry decisions. A
  retry inspects durable events plus live `vm.info`; it never repeats a
  `verified` dimension. Overall operation success requires every required
  dimension to be verified (or already observed at target) and durable config
  convergence; otherwise the operation remains retryable/inspectable, never
  succeeded.
- A terminal overall-completion marker may be recorded only after all
  dimensions and config are verified. It must be reconciled with the B4.1
  `has_pending_resize_or_live_compute_progress` predicate so `send`, `partial`,
  `ambiguous`, and unverified per-dimension progress remain pending; do not
  weaken migration refusal.

### 3.2 Same-desired no-op inspection and retry semantics

- Admission must not classify a same-desired `UpdateVm` as `MetadataOnly`
  while an unresolved live-compute operation/intent/progress marker exists or
  while live observed state differs from the desired target.
- When unresolved progress exists, either refuse a new conflicting `UpdateVm`
  with a typed precondition naming the unresolved operation id, or route only
  an explicit retry of that operation through inspection/convergence. Never
  create a second operation that falsely reports convergence.
- A fully observed target converges idempotently without a VMM side effect and
  records a no-op outcome; replay of a terminal operation returns its original
  result without re-dispatch.
- A same-desired update when observed differs requires inspection/retry; it
  must not report success from desired-state equality alone. Idempotency keys,
  CAS, and operation fingerprints remain preserved.

## 4. Gated live execution flow and failure rules

When all gates are enabled only in tests/qualified development builds:

1. **Admission:** validate CAS, gate/support proof, immutable reservation
   equality, current values within the reservation, growth-only target,
   explicit ACPI method, and checked arithmetic. Refuse before journaling on
   any failure; no operation row, event, definition write, or agent/VMM call.
2. **Claim/serialization:** acquire the single operation claim and per-VM
   lifecycle serialization; resolve races with power/lifecycle actions. No
   live VMM call on replay or without claim.
3. **Runtime preflight under lock:** inspect `vm.info`; require the supported
   running state, exact reservation match (`max_cpus`, `hotplug_method`,
   `hotplug_size`), valid starting observed compute, target within reservation,
   and no unsupported shrink. Any unreserved VM, reservation mismatch,
   unsupported state/method, or target outside gates fails typed **before** any
   `/vm.resize` call. Do not invent or round alignment; unproven granularity
   fails closed until B4.3 pins it.
4. **Per-dimension apply (deterministic CPU then memory):** skip dimensions
   already observed at target. For each changed dimension, record `send`, call
   the new reservation-aware live adapter seam (not the legacy `resize_vm`),
   send only `desired_vcpus`/`desired_ram` for that dimension through the
   post-send-unknown helper, then observe `vm.info`. Confirm `verified` only
   after VMM observation and atomic persisted `vm-config.json` rewrite/readback
   preserving reservation fields. On confirmed partial success, persist the
   confirmed current value before returning partial progress so respawn does
   not revert it.
5. **No implicit lifecycle side effect:** no stop, pause, resume, restart,
   respawn, implicit reboot, or automatic rollback across a VMM side effect.
   Shrink requires an explicit stopped/next-boot update or operator action.

Failure and ambiguity rules:

- **Pre-send deterministic refusal:** no VMM side effect, no config write,
  typed failure; admission refusals leave no journal row.
- **Post-send lost reply/timeout:** record `ambiguous`; executor keeps the
  operation non-terminal (`Running` / `InspectRequired`) with subject
  quarantine; no blind resend, success claim, or automatic retry loop.
- **Post-VMM config-write/readback failure:** ambiguous/inspect-required, not
  success; never repair/strip reservation or report convergence.
- **Partial success:** durable progress records confirmed dimension; operation
  remains retryable/inspectable, never terminal succeeded; retry converges only
  the remaining dimension.
- **Restart recovery:** inspect durable progress and live state, never resend
  blindly; inspect-required remains until operator resolution.
- **Host memory pressure/unsupported target:** typed truthful failure; not
  converted into overcommit, guest crash claim, or implicit restart.

## 5. Surface by package and explicit non-changes

| Surface | B4.2 bounded work | Explicit non-change / deferral |
|---|---|---|
| Proto (`proto/controlplane/control-plane-node.proto`, `gen/rust`) | Additive `optional uint64 expected_generation = 7` on `ResizeVmRequest`; internal live-support report field only if required and separately reviewed under ADR-014; workspace regeneration | No other request/response field repurposed; no public token; no hand-edited generated code; no `CoreOperationObservation` change unless durability requires a reviewed additive field |
| Model/types (`crates/cellhv-core-types`) | Typed live progress phase/dimension and refusal/event helpers if extracted; `UpdateVmEffect` classification only if needed; keep reservation model unchanged | `HostCapabilities.live_update_vcpus/live_update_memory` remain `false`; no token constants; no reservation bounds changes |
| Core store (`crates/cellhv-core-store`) | Reopen/replay validation and idempotent append for live-progress events; align pending-resize query with B4.2 phases; no schema change | No migration/table/column; no slot reservation; existing `events` table only |
| Core operations/admission (`crates/cellhv-core-operations`) | Default-false gate/support proof; CAS; reservation/growth checks; same-desired no-op inspection/retry classification; durable progress writes; migration pending/reserved refusal preserved | No new operation kind; no reservation change; no CP/BFF enablement; no migration capability |
| Core native API (`crates/cellhv-core-api`) | Preserve `If-Match`/strict parsing and map live gate/CAS/reservation/progress refusals to stable typed API errors; expose desired vs observed/progress inspection fields only if needed for truthfulness | No live capability advertisement; no `HostCapabilities` flag flip; no public token; no API claim of qualification |
| Core executor (`crates/cellhv-core-executor`) | Pre-send typed terminal refusal; post-send ambiguous/partial non-terminal `InspectRequired`/quarantine; restart inspect-not-resend; replay no-dispatch | No auto-retry loop; no rollback across VMM side effects; no lifecycle side effects |
| Agent core/adapter (`crates/chv-agent-core`) | Carry CAS/live intent through core-managed `ResizeVm` -> `UpdateVm`; report internal live support only when capable; preserve stopped path | Legacy authority/mode has no live feature or fallback; no public token; no direct legacy `resize_vm` live path |
| Hypervisor API/runtime (`crates/chv-hypervisor-api`, `crates/chv-agent-runtime-ch`) | New reservation-aware live compute adapter method with default typed unsupported; runtime gate/reservation preflight; gated `/vm.resize` execution under lifecycle lock; per-dimension progress callbacks/outcomes; persisted config rewrite/readback ambiguity | No implicit restart/stop/respawn; no guest-online claim; no shrink/virtio-mem; existing unreserved/stopped behavior unchanged; no migration/snapshot support expansion |
| CP/BFF (`crates/chv-controlplane-service`, `crates/chv-webui-bff`) | Compile/plumb additive proto field without enabling live admission; preserve reservation/pending-resize migration refusals | No CP migration; no live operator gate/allowance; no reservation/live BFF mutation; BFF `expected_generation` enforcement and 409 mapping stay B4.4 |
| UI (`ui/`) | None for live execution | No live controls, reservation editing, capability claim, or guest-usage claim; existing stopped-only message remains truthful |
| CLI (`cmd/chvctl`) | None for live execution | No live flags or `--expected-generation` live flow until B4.4; stopped compatibility unchanged |
| Docs/contracts (`docs/specs`, `docs/evidence`) | Plan/evidence and implementation disclosure only | No support-matrix, retirement row 7, ADR-050, or release claim until B4.3/B4.4 evidence |

## 6. B4.2 / B4.3 / B4.4 boundaries

| Slice | Purpose | Required evidence before next slice | Explicit non-claims |
|---|---|---|---|
| **B4.2 (this plan)** | Core/runtime live execution behind default-off internal gates, durable progress, CAS, fail-closed fences, fake-adapter tests | Targeted/full automated checks, migration-immutability proof (no slot consumed), high-risk disclosure, independent review to `NO FINDINGS` | No nested-KVM/guest qualification; no token/flag/UI/CLI/CP live enable; no migration/snapshot support claim; no production capability claim |
| **B4.3** | Nested-KVM lab qualification against pinned Cloud Hypervisor version and named guest matrix: CPU enumeration/online, ACPI memory online, growth/ceiling/alignment, no-op/retry idempotence, partial/lost-reply, host memory pressure, stop/start preservation, snapshot/restore/migration behavior | Reviewed evidence artifact with exact pinned versions/commands/guest results; no claim transfer across releases/guests | No token/default enablement from unit/fake tests alone; virtio-mem needs its own lane |
| **B4.4** | Capability tokens, default-off operator enablement, CP/BFF/UI/CLI live flows, enforced BFF CAS/409, truthful docs/row updates | Only after reviewed B4.3 evidence and separate maintainer enablement decision | No support claim beyond qualified scope; no legacy fallback; no overcommit implication |

B4.2 implementation must leave B4.3/B4.4 unclaimed and must not advertise or
enable live controls. Production builds continue to refuse running live compute
changes with the existing typed unsupported behavior.

## 7. Migration, rollback, and downgrade posture

- **Migration fail-closed:** any cross-host migration of a reservation-bearing
  VM or a VM with pending-resize/incomplete live-compute progress remains
  refused before journaling and before destination staging/dispatch with the
  B4.1 typed refusal. B4.2 progress events (`send`, `partial`, `ambiguous`, and
  non-terminal `verified` without overall convergence) must count as pending;
  do not silently infer convergence or weaken the predicate.
- **Snapshot/restore:** B4.1 reservation preserve-or-refuse remains unchanged;
  snapshot/restore of a VM with unresolved live progress should fail closed
  rather than snapshot an ambiguous compute state, unless separately reviewed
  and qualified.
- **No migration rollback:** events/JSON need no schema migration version bump.
  Rollback is disabling the internal live gate and preserving durable desired
  state/reservation definitions, never stripping fields or rewriting capacity.
- **Downgrade:** older binaries' strict `ComputeSpec` rejection and B4.1
  support fences remain the compatibility boundary; a downgraded agent is
  unproven and receives no live intent; restore pre-reservation backups only
  as an explicit operator action, never silently in place.
- **No silent repair:** never normalize reservation mismatch, never rewrite
  `max_vcpus` to boot count, never emit `hotplugged_size` for ACPI, never treat
  `virtio-mem` as `acpi`, and never claim success from an ambiguous side
  effect.

## 8. Test and qualification plan

### 8.1 Focused automated tests (hermetic, not qualification)

| Area | Required tests |
|---|---|
| Gates/support fence | Default-false gate/support proof refuses live update before journaling/events/VMM side effects; absent/stale/downgraded proof refuses; production `HostCapabilities` flags false; no public token advertised; Core/executor/runtime each re-check |
| Proto/CAS | Additive `expected_generation = 7` round-trip/regeneration; live missing/zero/invalid/stale fails before journaling; positive matching succeeds; stopped compatibility enforces when present and preserves absent behavior; no field reuse; legacy authority fail-closed |
| Reservation/preflight | Unreserved, reservation mismatch, over-ceiling, shrink, `virtio-mem`, unsupported method/state, unaligned/unproven granularity, and malformed vm.info refuse before `/vm.resize` or config write |
| Progress events | Deterministic thread-safe append/idempotency; reopen/replay preserves `cpu`/`memory` × `send`/`verified`/`partial`/`ambiguous`; no secrets/host paths; malformed/unknown rejected; conflict reuse fails closed; pending predicate treats nonterminal phases as pending |
| Same-desired/no-op | Unresolved marker prevents `MetadataOnly` false convergence; same desired with observed mismatch requires inspection/retry; fully observed target converges idempotently with no VMM call; duplicate operation/retry does not repeat verified dimension |
| Runtime apply/ambiguity | CPU-then-memory ordering; per-dimension skip; only changed field sent; post-send timeout/lost reply records ambiguous/InspectRequired; post-VMM config write/readback failure ambiguous; partial progress persisted before return; no stop/pause/resume/restart/respawn/auto-retry; persisted config preserves reservation and readback verifies |
| Recovery/replay | Restart recovery inspects instead of resending; replay never dispatches live VMM call; operator resolution path remains inspect-required until explicit action |
| Migration/pending | Reservation-bearing and pending-resize/live-progress VMs refuse cross-host migration before journaling/staging/dispatch; completed non-pending control case; no destination downgrade |
| Regression/non-claims | Existing stopped/next-boot compute convergence, B4.1 reservation create/payload/restore/migration-refusal tests stay green; legacy direct resize path unused for live; UI/CLI/CP no live enablement; docs make no qualification claim |

### 8.2 Validation gates before B4.2 merge

Targeted first, then full repository gates:

```bash
cargo check -p cellhv-core-types
cargo test -p cellhv-core-types
cargo clippy -p cellhv-core-types --all-targets -- -D warnings
# repeat targeted check/test/clippy for touched packages, expected to include:
# cellhv-core-operations, cellhv-core-store, cellhv-core-executor,
# cellhv-core-api, chv-agent-core, chv-hypervisor-api,
# chv-agent-runtime-ch, and any touched control-plane/BFF crates

cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo clippy --workspace -- -D warnings
cargo build --workspace
make docs-check
python3 -B scripts/check-docs-links.py
```

Also require:

- migration-immutability proof that no Core/CP migration or pinned hash was
  added or edited (`tests/fixtures/immutable-migrations.sha256` unchanged), and
  an explicit statement that no migration slot was consumed; if a migration is
  ever proven necessary, stop and follow the reviewed slot process;
- regenerated `gen/rust` diff and ADR-014 review note for the additive proto
  field;
- independent read-only review returning `NO FINDINGS`;
- no nested-KVM qualification claim (that is B4.3).

## 9. High-risk disclosure and acceptance gates

**High-risk areas the implementation PR must disclose explicitly per
`CONTRIBUTING.md`:** lifecycle authority/idempotency and crash-recovery
semantics; mixed-version agent compatibility fence; durable event/progress
durability and replay; Cloud Hypervisor `/vm.resize` mutation and post-send
ambiguity/config-write consistency; migration fail-closed admission; CAS and
authorization boundaries; denying secrets/host-path leakage in events/errors.
Link verification evidence in the PR, not just compilation.

**B4.2 merge acceptance gates:**

1. Plan scope is bounded to the default-off Core/runtime live path; production
   behavior and `HostCapabilities` live flags remain false with no public
   token.
2. All gate/support/CAS/old-agent refusals happen before journaling or side
   effects and are typed and tested; `ResizeVmRequest.expected_generation = 7`
   is additive, enforced for live, and regenerated.
3. Durable per-dimension progress events are idempotent, reopen/replay-safe,
   free of secrets/host paths, and drive truthful partial/ambiguous/retry
   semantics without repeating verified dimensions.
4. Same-desired no-op cannot falsely report convergence; unresolved progress
   requires inspection/retry; restart/replay inspect rather than resend.
5. `/vm.resize` execution only occurs behind all gates under the lifecycle
   lock, CPU-then-memory, growth-only, no implicit lifecycle side effect, and
   with ambiguous/partial outcomes non-terminal/inspectable.
6. Pending-resize/reservation-bearing migration remains fail-closed before
   journaling; B4.1 reservation/restore/snapshot behavior is unchanged.
7. Implementation diff contains no migration files and no reserved migration
   slot; targeted plus full validation ladder and independent review pass.
8. B4.2 evidence claims no B4.3 nested-KVM/guest qualification, no B4.4
   token/UI/CLI/CP enablement, no migration/snapshot support, no guest-online
   or host-RAM guarantee, and no issue closure or retirement-row expansion.
