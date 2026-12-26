# Issue #1249 plan: NMI injection end to end

**Status:** bounded execution plan (2026-12-25), recorded before implementation.
**Issue:** #1249 (inject a non-maskable interrupt into a running guest through
adapter, Core/runtime, proto, agent/CP, BFF, CLI, optional UI, and audit).

**Baseline:** `/root/chv-1249` on `feat/1249-nmi-injection` at `cee9a380`.
Core migrations end at `0018_migration_destination_staging.sql`; CP migrations
end at `0110_vm_platform_identity.sql` (CP `0109` remains reserved for P7-6).
Pinned Cloud Hypervisor is v53.0; its OpenAPI defines bodyless
`PUT /api/v1/vm.nmi` with success `204` and prerequisite *VM booted*.
`docs/specs/ops/cloud-hypervisor-reference.md:126` already records that
endpoint/prerequisite.

**Design authority:**
[`cloud-hypervisor-reference.md`](../specs/ops/cloud-hypervisor-reference.md),
[`ADR-050`](../specs/adr/050-retire-legacy-authority.md),
[`legacy-authority-retirement.md`](../specs/ops/legacy-authority-retirement.md),
[`2026-12-25-ch-v53-next-phase-plan.md`](2026-12-25-ch-v53-next-phase-plan.md),
and [`CONTRIBUTING.md`](../../CONTRIBUTING.md) high-risk rules.

This document is a plan only until product edits begin. NMI injection is a
high-risk, guest-crashing operator diagnostic: the PR must disclose the risk,
link verification evidence, and state rollback/non-claims explicitly.

## 1. Scope, truthfulness, and non-claims

### 1.1 In scope

A Core-managed, journaled, non-desired-state VM operation plus legacy support:

1. **Adapter/runtime:** `HypervisorAdapter::inject_nmi`; process adapter sends
   bodyless `PUT /api/v1/vm.nmi` under the per-VM lifecycle lock and accepts
   `200`/`204`, using the mutating-request path so post-send ambiguity is not
   mistaken for a pre-send failure. Core runtime executes
   `OperationKind::InjectNmiVm` only after proving durable observed `Running`
   and re-probing the live hypervisor for `Running` immediately before the
   adapter call.
2. **Core model/journal:** `OperationKind::InjectNmiVm`,
   `MutationCommand::InjectNmiVm { vm_id }`, Core migration `0019` extending
   the operations kind/VM-subject `CHECK`s, and journal-only acceptance
   (no desired-state write, no VM version bump, no desired power-state intent).
3. **Proto/agent:** `InjectNmiVmRequest { meta, node_id, vm_id }`, `rpc
   InjectNmiVm`, and additive `CORE_OPERATION_KIND_INJECT_NMI_VM = 14` for
   `GetOperationStatus`. Agent handler is Core-routed in core-managed mode
   (following `PauseVm`/`SnapshotVm`), retaining the legacy direct path for
   explicitly legacy nodes. Row 89 classifies `InjectNmiVm` as `CoreRouted`.
4. **Control plane:** `LifecycleService::inject_nmi_vm` admission requires
   strict durable desired+observed `Running` before journaling a fresh
   operation, follows the accept-only/journal audit pattern, refreshes
   admission evidence (an observation older than the 45-second inventory
   staleness bound fails closed as unobserved), dispatches through the
   orchestrator, and is observable through `GetOperationStatus`.
5. **BFF/CLI/UI:** admin-only BFF mutation action `"nmi"` with audit coupling;
   `chvctl vm nmi <vm-id>` with confirmation; optional VM-detail
   Advanced/Diagnostics action whose confirmation says exactly
   "This may crash the guest OS".
6. **Validation/qualification:** fake-socket unit tests prove the exact
   `PUT /api/v1/vm.nmi` request line and bodyless request, non-running refusal
   makes zero CH HTTP calls, and a live pinned-CH v53.0 qualification proves a
   running Linux guest reacts to the NMI (serial/dmesg panic evidence using
   `kernel.unknown_nmi_panic=1` or `panic_on_unrecovered_nmi`).

### 1.2 Explicit non-claims and out of scope

- **No automatic guest recovery, reboot, pause, or coredump.** NMI is a
  diagnostic side effect. It never writes desired power state, never stops or
  restarts a guest, and never claims the guest survived or crashed without
  external observation.
- **No NMI to non-running/unknown VMs.** Stopped, created, paused, failed,
  unknown/unobserved, transitioning, deleted, and missing VMs are refused with
  a typed error before any CH HTTP request. The refusal is enforced at CP
  admission, again in Core/runtime under the authoritative state check, and in
  the legacy agent path from cache evidence; fail closed rather than probing CH
  first.
- **No blind replay after restart.** An interrupted `Running` NMI operation is
  `InspectRequired` under the ordinary restart policy. It must never be
  automatically re-sent, because the first NMI may already have reached the
  guest before the agent died.
- **No NMI while the VM state is merely desired Running.** Both desired and
  observed state must be Running (where durable desired state exists); an
  unobserved or stale state fails closed.
- **No new CP migration** (CP `operations.operation_type` is
  application-validated). No editing of historical migrations, `CHANGELOG.md`,
  `Cargo.lock`, or `ui/package-lock.json`. No legacy fallback from a
  core-managed failure.
- **No promise of guest kdump success on every image.** Qualification proves a
  deterministic Linux NMI reaction on the pinned guest/kernel used for
  evidence; kdump requires a configured crash kernel and is only claimed if
  actually observed in that run.

## 2. Bounded design

### 2.1 Core types, commands, admission, and store

- `crates/cellhv-core-types/src/lib.rs`: add `OperationKind::InjectNmiVm`
  (non-volume subject). Default `Operation::restart_policy` already maps an
  interrupted `Running` operation to `InspectRequired`; add a regression test
  pinning that NMI does not get a resume/replay policy.
- `crates/cellhv-core-operations/src/lib.rs`:
  - Add `MutationCommand::InjectNmiVm { vm_id: VmId }`; include it in
    `subject()`/`vm_id()`/`kind()`.
  - In desired-state admission validate safe `vm_id`, require
    `current.resource_version == expected` (store re-checks under its lock),
    and require strict running evidence:
    - `observed_power_state == Unknown` → typed `Refused` with code
      `INJECT_NMI_VM_STATE_UNOBSERVED`;
    - `observed_power_state != Running` or
      `requested_power_state != Running` → typed `Refused` with code
      `INJECT_NMI_VM_NOT_RUNNING`;
    - otherwise journal-only `Ok(None)`. No desired VM row/version change.
  - Add tests for stale version, missing/unknown/stopped/paused states, wrong
    desired state, safe-id rejection, canonical request/idempotency behavior,
    and journal-only acceptance.
- Core migration `crates/cellhv-core-store/migrations/0019_inject_nmi_operation.sql`:
  - Rebuild `operations` following the `0014`/`0017` full-row/index-preserving
    precedent; add `'inject_nmi_vm'` to both the full kind `CHECK` and the
    VM-subject `CHECK`; preserve all child references, row order, and the five
    operation indexes. Rollback is roll-forward only; document that a binary
    rollback requires a pre-0019 database backup.
  - Register `0019` in `cellhv-core-store` `MIGRATIONS`, append only its new
    hash to `tests/fixtures/immutable-migrations.sha256` (never edit historical
    pins), and add migration/reopen tests mirroring `0014`/`0017` coverage:
    accepts `inject_nmi_vm` with VM subject, rejects volume/both/neither
    subjects, preserves existing rows/indexes.
- `crates/cellhv-core-store/src/lib.rs`: add `OperationKind::InjectNmiVm` to
  `operation_kind_text`, `parse_operation_kind`, and the journal-only desired-
  state branch in `persist_accepted_desired_state` (rejects a desired VM row,
  requires an expected VM version and matching current version). Add store
  roundtrip/acceptance tests, including no desired-state mutation and
  interrupted-running `InspectRequired` coverage.
- `crates/cellhv-core-executor/src/lib.rs`: add typed public codes
  `InjectNmiVmNotRunning` (`INJECT_NMI_VM_NOT_RUNNING`),
  `InjectNmiVmStateUnobserved` (`INJECT_NMI_VM_STATE_UNOBSERVED`), and (if
  useful for missing VM) `InjectNmiVmNotFound` (`INJECT_NMI_VM_NOT_FOUND`).
  Keep error JSON public-safe; no secret/path leakage.

### 2.2 Proto and generated contracts

- `proto/controlplane/control-plane-node.proto`:
  - Add `InjectNmiVmRequest` identical in shape to `PowerButtonVmRequest`
    (`RequestMeta meta = 1; string node_id = 2; string vm_id = 3;`) and
    `rpc InjectNmiVm(InjectNmiVmRequest) returns (AckResponse);`.
  - Add `CORE_OPERATION_KIND_INJECT_NMI_VM = 14` with a comment that the
    operation is a journal-only VM-subject diagnostic, not a desired-state
    mutation.
- Regenerate Rust with `cargo build --workspace`; never hand-edit `gen/rust`.
- Update every `LifecycleService` impl/mock/stub and adopted-RPC audit list
  affected by the new RPC (server, lifecycle trait, node client, integration
  and audit tests, CP fake agents, migration/reaper/volume-migration macros,
  BFF test stubs).

### 2.3 Adapter, process runtime, and Core runtime

- `crates/chv-hypervisor-api/src/lib.rs`: add
  `async fn inject_nmi(&self, vm_id: &str, operation_id: Option<&str>) ->
  Result<(), ChvError>` adjacent to `power_button`. A default `Unimplemented`
  body keeps unrelated test doubles fail-closed; override it in the process
  adapter and `chv-agent-runtime-ch` mock (and any workspace adapter used for
  NMI tests).
- `crates/chv-agent-runtime-ch/src/process.rs`:
  - Add `inject_nmi_locked` / trait `inject_nmi` holding `vm_op_lock(vm_id)`,
    resolving only the tracked socket (`get_vm_socket`, no HTTP probe), and
    sending `Self::ch_api_mutating_request(&api_socket, "PUT",
    "/api/v1/vm.nmi", None, "vm.nmi")`, then `expect_status(status, "vm.nmi")`
    (`200`/`204`). Log with `tracing`, never `println!`.
  - Extend the fake CH socket harness to capture the request line (method +
    path) and body: test success returns 204 and observes exactly
    `PUT /api/v1/vm.nmi` with no body; test unexpected status/post-send
    failure maps to the mutating/ambiguous behavior appropriate to the caller.
    Add a zero-request test at the runtime/agent seam (below), proving refusal
    never opens/sends to the CH socket. Do not add a CH `vm.info` preflight to
    `inject_nmi`.
- `crates/chv-agent-runtime-ch/src/mock.rs`: implement `inject_nmi`, recording
  calls (e.g. `nmi_calls`) and supporting scripted failure while leaving VM
  state unchanged.
- `crates/chv-agent-runtime-ch/src/core_runtime.rs`:
  - Add `OperationKind::InjectNmiVm` execution arm parsing
    `MutationCommand::InjectNmiVm { vm_id }`; validate safe id.
  - Before any adapter call, require the bound Core `AuthorityHandle`, read the
    VM definition, and enforce strict state: missing VM → NotFound typed
    refusal, `Unknown` → `InjectNmiVmStateUnobserved`, `observed != Running`
    or `requested != Running` → `InjectNmiVmNotRunning`. Durable observation
    has no freshness timestamp, so re-probe the live adapter and require a
    live `Running` state (a failed/unavailable probe fails closed as
    unobserved; a missing VM maps to not-found) without mutating durable state
    or invoking the NMI. Only then call
    `adapter.inject_nmi(vm_id, Some(op_id))`; map errors to typed failures
    (add `ChvError`/precondition mappings if adapter returns one). Do not write
    observed/desired power state on NMI.
  - Add Core runtime tests (in `core_runtime.rs` or its test module): running
    VM invokes adapter once and succeeds; stopped/paused/created/unknown/
    missing/desired-Stopped all return the typed failure with zero adapter
    calls and zero fake-CH socket requests; no desired-state/version change;
    interrupted operation is not replayed.
- `crates/chv-agent-core/src/vm_runtime.rs`: add `inject_nmi` wrapper delegating
  to the adapter (no runtime-status mutation).

### 2.4 Agent legacy/Core routing and Row 89

- `crates/chv-agent-core/src/legacy_core_adapter.rs`: add
  `LegacyVmMutation::InjectNmi { vm_id }` mapped to
  `MutationCommand::InjectNmiVm` through `build_vm_intent` (safe id,
  expected Core version, legacy operation/idempotency scope unchanged). Add
  adapter tests for canonical command, fingerprint, and invalid id.
- `crates/chv-agent-core/src/agent_server.rs`:
  - Implement `LifecycleService::inject_nmi_vm` in the `PauseVm`/`SnapshotVm`
    Core-routed shape: validate `node_id`/`vm_id`/`meta`; in `core_authority`
    mode derive expected version with `legacy_expected_core_version`, adapt
    `LegacyVmMutation::InjectNmi`, `authority.submit(...)`, and wait for the
    terminal outcome via `core_accept_ack_result_wait_for_terminal` so typed
    failure codes survive to the CP ack.
  - Legacy path (no `core_authority`): run stale-generation check, then read
    strict desired+observed `Running` evidence from `NodeCache`
    (`vm_power_states`). Missing/unobserved/not-Running refuses with a typed
    `failed_precondition` error carrying `INJECT_NMI_VM_NOT_RUNNING` /
    `INJECT_NMI_VM_STATE_UNOBSERVED` and makes **zero** adapter/CH calls.
    Only proven-running calls `vm_runtime.inject_nmi`.
  - Map `CoreOperationKind::InjectNmiVm` in `GetOperationStatus` to
    `OperationKind::InjectNmiVm` + VM subject, including all status-identity
    allowlists/validation branches and observation tests.
  - Row 89 `row89_effectors!`: add
    `InjectNmiVm => ("inject_nmi_vm", "9", "grpc-lifecycle", CoreRouted, ...)`
    with decision/evidence text and an evidence test name implemented by the
    new tests; add its `invoke` arm; update expected `CoreRouted` count
    (25→26) and total (49→50). Update the mirrored table in
    `docs/specs/ops/legacy-authority-retirement.md`.
  - Add agent tests: core-managed NMI routes to Core and waits/enforces typed
    refusal; legacy non-running/unobserved refuses with no adapter calls;
    legacy running succeeds; Row 89 completeness/evidence tests pass.

### 2.5 Control plane lifecycle, orchestrator, client, and audit

- `const proto` client (`crates/chv-controlplane-service/src/node_client.rs`):
  add `inject_nmi_vm(node_id, vm_id, generation, operation_id, requested_by)`
  mirroring `power_button_vm` with timeout/circuit-breaker instrumentation.
- `crates/chv-controlplane-service/src/lifecycle.rs`:
  - Add trait method `inject_nmi_vm(request: proto::InjectNmiVmRequest, audit:
    Option<&AdoptedAudit<'_>>) -> Result<proto::AckResponse, ...>`.
  - Implement admission:
    1. Parse node/vm ids and meta; validate node admission as for other VM
       lifecycle operations (no removed-node allowance; NMI is not a cleanup).
    2. Recognize an exact replay by caller operation id/idempotency identity
       **before** the power gate, so a retry of an NMI that crashed the guest
       returns the existing operation state instead of being refused as
       non-running. A fresh operation runs the strict power gate.
    3. Load durable VM state via `load_resize_attached_vm_state` and add an
       NMI-specific strict check (reuse the semantics of
       `check_resize_online_vm_state` but NMI-specific messages/codes):
       missing → `NotFound` or `404 INJECT_NMI_VM_NOT_FOUND`; missing/unknown
       observed or desired → `INJECT_NMI_VM_STATE_UNOBSERVED`; any non-Running
       desired/observed → `INJECT_NMI_VM_NOT_RUNNING`. Use a durable typed
       `ControlPlaneServiceError::ClusterApi { status: 409, code, message }`
       (or equivalent mapping preserving the code to gRPC/HTTP) so the refusal
       is typed and no operation is journaled for a fresh refused request.
    4. Journal the operation as `"InjectNmiVm"` with
       `create_operation_and_emit_with_correlation`/accept-only pattern: no
       desired-state write, no `vm_desired_state` generation change. Include
       the caller operation identity/discriminator so repeated operations at
       the same VM generation remain distinct unless the same request identity
       is replayed. Backfill correlation/dispatch payload only if needed; no
       destination payload.
    5. Accept via `accept_operation_adopted(&operation_id, audit)` so audit
       outbox coupling/commit matches `SnapshotVm`/`CoredumpVm`.
  - Add lifecycle tests: running admission accepted/audited; stopped, paused,
    created, failed, unknown, missing desired, missing observed, deleted/missing
    VM all refused before journaling with typed codes; replay after guest
    stopped returns existing operation; no desired-state/generation change;
    audit outbox committed once.
- `crates/chv-controlplane-service/src/orchestrator.rs`:
  - Add dispatch arm `"InjectNmiVm" => client.inject_nmi_vm(...)`.
  - Deliberately do **not** add NMI to `VM_LIFECYCLE_OPS` (it is a journal-only
    diagnostic with no desired power intent, like `SnapshotVm`/`CoredumpVm`).
  - Add `"InjectNmiVm"` to `is_execution_acked_operation` (agent waits for the
    terminal Core outcome) and `is_core_execution_observed_operation` +
    `core_operation_status_identity` mapping to
    `CoreOperationKind::InjectNmiVm`, so a lost ack reconciles through the
    durable Core journal. Add tests proving dispatch, typed refusal propagation,
    observation identity, and non-participation in desired-power ordering.
- `crates/chv-controlplane-service/src/server.rs`: add audited
  `audited_adopted_lifecycle_call!` wrapper for `InjectNmiVm` /
  `inject_nmi_vm`, and include it in adopted server-audit test fixtures.

### 2.6 BFF, CLI, and optional UI

- `crates/chv-controlplane-service/src/bff_mutations.rs`:
  - `mutate_vm` action `"nmi"` calls `lifecycle_service.inject_nmi_vm` with the
    existing adopted-audit coupling (so the BFF `log_mutation` ticket is
    committed by acceptance) and maps typed errors to the BFF response.
  - Because NMI does not advance the desired generation, `build_meta`'s empty
    operation id would otherwise collide on the same per-generation auto key
    across distinct NMI invocations. For action `"nmi"`, accept an optional
    safe caller `operation_id` (or mint a fresh unique id per request, e.g.
    `nmi-{gen_resource_id()}`) and carry it in `RequestMeta.operation_id`.
    Reuse a caller-supplied id only for exact client retries; a new operator
    invocation gets a new operation. Validate/cap the id and reject malformed
    values before dispatch. Add tests: two successive NMIs produce two distinct
    operations; same operation id replays; non-running refusal preserves code;
    admin audit coupling commits.
- `crates/chv-webui-bff/src/handlers/vms.rs`:
  - In `mutate_vm`, after parsing `action`, require admin for `"nmi"` via
    `require_admin(&claims)` (before ownership/audit/dispatch). Operators and
    viewers get 403 with no operation/CH call. Keep audit logging
    (`log_mutation` plus ticket) and route `"nmi"` (and its optional
    `operation_id`) through `state.mutations.mutate_vm`.
  - Add BFF tests: operator/viewer forbidden, admin accepted, audit row
    written once, non-running 409/typed refusal, invalid operation id 400.
- `cmd/chvctl/src/commands/vm.rs`: add `Nmi { vm_id }` subcommand; require
  interactive/explicit confirmation (`Confirmation::confirm("inject NMI into",
  &vm_id)` with clear crash warning), then POST `/v1/vms/mutate` with
  `{"vm_id": ..., "action": "nmi", "force": false, "operation_id": ...}` using
  a fresh generated request id. Add CLI unit tests for payload/confirmation.
- UI (optional but included for completeness): add `'nmi'` to the instance
  action id/definition plumbing and render an **Advanced / Diagnostics**
  action on VM detail (visible/enabled consistent with admin gating) that opens
  a confirmation dialog containing exactly `This may crash the guest OS`, then
  invokes the mutation with a fresh operation id. Add a component/route test
  for confirmation/cancel and that mutation is not sent until confirmed.
  Re-run Svelte check/build with Node 22.

## 3. Validation ladder and qualification

### 3.1 Targeted validation during implementation

```bash
cargo check -p cellhv-core-types -p cellhv-core-operations -p cellhv-core-store -p cellhv-core-executor
cargo test -p cellhv-core-types -p cellhv-core-operations -p cellhv-core-store -p cellhv-core-executor
cargo test -p chv-hypervisor-api -p chv-agent-runtime-ch nmi
cargo test -p chv-agent-core nmi
cargo test -p chv-controlplane-service nmi
cargo test -p chv-webui-bff nmi
python3 tests/test_migrations_immutable.py
cargo test -p cellhv-core-store migration
```

Required issue/workspace gates before PR:

```bash
cargo build --workspace
cargo test -p chv-agent-runtime-ch nmi
cargo test -p chv-controlplane-service nmi
cargo clippy --workspace -D warnings
cargo fmt --all --check
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
# if UI changed, with Node 22:
PATH=/tmp/opencode/node22/bin:$PATH bash -lc 'cd ui && npm run check && npm run build'
```

Run any repository migration/architecture guard tests touched by the files
changed (including `tests/test_cellhv_core_architecture.py` and migration
immutability).

### 3.2 Live pinned-CH qualification

- Use `/usr/local/bin/cloud-hypervisor` v53.0 with `/dev/kvm` and a Linux guest
  (existing qualified asset or rebuilt from available cloud image). Boot with
  serial console capture; configure the guest with
  `kernel.unknown_nmi_panic=1` (or `panic_on_unrecovered_nmi=1`), confirm the
  sysctl inside the guest, then inject NMI through the CHV path (prefer
  end-to-end `chvctl vm nmi` -> BFF -> CP -> agent/Core -> CH; if full stack is
  unavailable, run the CHV runtime/adapter against real CH and document the
  scope precisely).
- Capture and record in `docs/evidence/nmi-injection-v53.0.md`:
  - pinned CH version/host/kernel/guest image;
  - exact command/request that issued the NMI and operation/audit ids;
  - serial/dmesg excerpt showing Linux received the NMI and panicked (or the
    configured NMI panic/kdump reaction), with command timestamps;
  - a non-running VM refused with the typed code and no CH NMI request;
  - mock/fake-socket test results proving `PUT /api/v1/vm.nmi` bodyless;
  - explicit non-claims (not a production kdump guarantee; no other guests
    qualified; lab evidence only).

## 4. Risks, mitigations, rollback, and non-claims

- **Guest crash/data loss by design.** Admin-only BFF/CLI/UI confirmation,
  explicit "This may crash the guest OS" warning, typed audit trail, and no
  retry/replay of ambiguous sends. Document in operator-facing PR text that
  NMI is a diagnostic and may panic the guest.
- **Double injection on retry.** Distinct per-invocation operation identity for
  BFF/CLI/UI plus exact-operation replay; Core idempotency/fingerprint binds
  the command, and interrupted `Running` becomes `InspectRequired`, never
  re-sent.
- **Race with stop/pause.** CP admission checks durable Running before
  journaling; Core admission re-checks, and the Core store transaction
  re-checks the NMI predicate at acceptance; runtime re-reads authoritative
  observed+desired Running and calls the atomic adapter operation that probes
  live Running and sends the NMI under the same per-VM lifecycle lock as
  pause/resume/stop/delete and lease-loss pausers (Core runtime and legacy
  handler both use it). Any missing/unknown/stale/future/unavailable state
  fails closed; a pause/stop winning the lock prevents any `vm.nmi` request.
- **Migration compatibility.** New Core migration `0019` is roll-forward only;
  historical migration hashes stay untouched and only `0019`'s pin is added.
  Pre-0019 binaries cannot read the schema; binary rollback requires a
  pre-0019 DB backup. No CP migration is introduced.
- **Non-claims:** no promise that every guest reacts to NMI; no kdump claim
  beyond observed qualification; no guarantee that a non-Linux guest panics;
  no NMI support for stopped/paused/unobserved VMs; no legacy fallback from
  Core-managed mode; no change to `PowerButtonVm` behavior.

## 5. Expected files and tests (bounded execution scope)

- Core: `crates/cellhv-core-types/src/lib.rs`,
  `crates/cellhv-core-operations/src/lib.rs`,
  `crates/cellhv-core-store/src/lib.rs`,
  `crates/cellhv-core-store/migrations/0019_inject_nmi_operation.sql`,
  `crates/cellhv-core-executor/src/lib.rs`,
  `tests/fixtures/immutable-migrations.sha256`.
- Proto/generated: `proto/controlplane/control-plane-node.proto` (+ regenerated
  `gen/rust`, never hand-edited).
- Adapter/runtime: `crates/chv-hypervisor-api/src/lib.rs`,
  `crates/chv-agent-runtime-ch/src/process.rs`,
  `crates/chv-agent-runtime-ch/src/mock.rs`,
  `crates/chv-agent-runtime-ch/src/core_runtime.rs`.
- Agent: `crates/chv-agent-core/src/vm_runtime.rs`,
  `crates/chv-agent-core/src/legacy_core_adapter.rs`,
  `crates/chv-agent-core/src/agent_server.rs`.
- CP: `crates/chv-controlplane-service/src/lifecycle.rs`,
  `orchestrator.rs`, `node_client.rs`, `server.rs`, `bff_mutations.rs`, and
  affected test/stub macros (`tests.rs`, `integration_tests.rs`,
  `server_audit_tests.rs`, `migration_reaper.rs`, `migration_shared.rs`,
  `volume_migration.rs`).
- BFF/CLI/UI: `crates/chv-webui-bff/src/handlers/vms.rs`,
  `cmd/chvctl/src/commands/vm.rs`, relevant UI action/type/detail components
  and tests.
- Docs/evidence: this plan,
  `docs/specs/ops/legacy-authority-retirement.md` (Row 89 table),
  `docs/evidence/nmi-injection-v53.0.md`. Do not edit `CHANGELOG.md`.

## 6. Delivery checklist

1. Implement in `/root/chv-1249` on `feat/1249-nmi-injection`; no unrelated
   changes to #1247 migration tuning or other in-flight lanes.
2. Run targeted tests/clippy/fmt, then full workspace/migration/UI gates.
3. Run live pinned-CH qualification and record truthful evidence.
4. Independent review loop(s) to `NO FINDINGS`; fix every finding and re-review.
5. Open PR with `Refs #1249` (never closing keywords), high-risk disclosure,
   verification evidence links, rollback and non-claims; merge only after
   approval and green checks.
