# Core-Managed Live Migration and Re-Homing Design Addendum

**Status:** Proposed design (Phase 7 P7-2, 2026-12-21). Design and decision
record only; no runtime behavior, schema, proto, capability, or qualification
is claimed by this document.
**Phase:** [Phase 7 plan](../../plans/2026-12-20-phase-7-core-live-migration-and-lab-qualification.md)
§2.2 (P7-2), resolving the design gates for P7-3 through P7-6.
**Extends:** [`live-migration-cluster-spec.md`](live-migration-cluster-spec.md)
and [`chv-live-migration-v1`](../contracts/chv-live-migration-v1.md), within
[ADR-033](../adr/033-live-migration-shared-storage.md), as amended by
[ADR-056](../adr/056-migration-memory-stream-tls.md) (implemented in #1246,
unqualified) for native TLS on `tcp:` memory streams. Those documents remain
authoritative for the migration protocol, phases, typed refusal registry,
cutover rules, and lease mechanics; this addendum decides how that protocol is
hosted under CellHV Core authority and how explicit node re-homing uses it.
**Contracts:** Existing contract codes in
[`chv-live-migration-v1`](../contracts/chv-live-migration-v1.md) §5 are
unchanged. Any new code, proto value, migration, or API field named below is
explicitly **proposed** and requires its own additive implementation PR and
contract update; this addendum invents no contract refusal code.

## 1. Scope, truthfulness, and non-claims

This addendum answers the P7-2 design questions:

1. the Core authority/operation model for shared-storage live migration;
2. safety-invariant ownership and enforcement;
3. cancellation, restart, and recovery;
4. explicit CP-driven drain and re-homing;
5. unconditional migration-network isolation; and
6. the P7-3..P7-6 implementation and validation slices.

It does **not**:

- claim that core-managed migration is implemented. The current behavior is:
  `chv-agent-core` returns `unimplemented` for `migrate_vm` and
  `cancel_migration` when Core authority is active
  (`crates/chv-agent-core/src/agent_server.rs`), CellHV Core has no migration
  operation kind, CP `migration_shared.rs` drives the legacy desired-state and
  migration RPC path, and core-managed drain blocks without a re-home path;
- claim E09 qualification. The E09 two-node lab lane ran with both agents in
  `authority_mode=legacy`; `E09-qual` (3- and 5-node runs, 100 consecutive
  migrations, blackout SLO, split-VM injection at scale, capability
  negotiation, capacity/CPU-baseline checks) remains unrun
  ([`E09-live-migration.md`](../../evidence/cluster-1.0/E09-live-migration.md));
- claim high availability, automatic failover, self-healing, or automatic
  evacuation on node failure;
- delete or retire legacy migration code, change `migration.live` fence
  behavior, or close #1050. #1050 remains **OPEN/NO-GO**;
- claim release qualification, production readiness, blackout targets, or
  that the operator WireGuard lab tunnel is an E03 VLAN qualification; or
- change the disposition status of any row in
  [`legacy-authority-retirement.md`](../ops/legacy-authority-retirement.md);
- claim that native TLS for the Cloud Hypervisor migration memory stream
  (ADR-056) is qualified. L3b implementation is present and fail-closed
  (#1246), but the existing lab lanes predate it and remain plaintext under
  mandatory D-CL7 isolation; absent nested-KVM packet-capture evidence in
  `docs/evidence/migration-memory-stream-tls-1246.md`, this addendum does not
  describe the stream as qualified encrypted migration.

## 2. Verified baseline facts

These facts bound the design and are implemented today:

| Area | Current fact | Evidence |
|---|---|---|
| Core operation model | `OperationKind` has 21 variants and `MutationCommand` mirrors them; none is a migration. Operations use the single durable journal, `(scope, key)` idempotency, canonical-request fingerprint, claims/tokens, terminal outcomes, and restart `InspectRequired` classification. | `crates/cellhv-core-types/src/lib.rs`, `docs/specs/cellhv-core-operation-model.md`, `docs/specs/cellhv-core-journal-executor.md` |
| Core executor | One `CoreVmRuntime` effector, one effect at a time per VM subject, one concurrency permit per admitted effect, no automatic retry of a claimed ambiguous effect, and cancellation leaves `Running` / becomes `InspectRequired`. `RuntimeFailure` has no migration-specific code yet. | `crates/cellhv-core-executor/src/lib.rs` |
| Core migrations | Core store migrations end at `0014_pause_resume_operations.sql`; shipped migrations are immutable. | `crates/cellhv-core-store/migrations/` |
| Core RPC observation | `CoreOperationKind` proto values are 1–10 only. | `proto/controlplane/control-plane-node.proto` |
| CP shared migration | `migration_shared.rs` runs the shared-storage state machine over the CP `migrations` row, committing `handoff_prepared(E+1)` tickets, creating the destination standby through legacy `apply_vm_desired_state`, dispatching legacy `migrate_vm`, recording `send_invoked_at`, recording `cutover_at`, activating `E+1`, and committing placement. | `crates/chv-controlplane-service/src/migration_shared.rs`, `migration.rs`, `migration_reaper.rs`, `orchestrator.rs` |
| CP durable schema | `migrations` is created by `0038_migration_operations.sql`; restart bookkeeping is `0065`; cancel/reaper/agent-cancel fields are `0045`/`0063`/`0070`; shared fields are additive in `0085` (`mode`, `cutover_at`, `preflight_report_json`, `intent_recorded_at`), `0086` (`send_invoked_at`, endpoint data), `0087` (`handoff_operation_id`, one-active-per-VM index); E08's `volume_migrations` is `0103`. | `cmd/chv-controlplane/migrations/` |
| Shared phases/contracts | `Pending → PreflightPassed → Prepared → Transferring → Cutover → Activating → Completed`, terminal `Failed`/`RolledBack`/`NeedsAttention`; proto `MigrationPhase` reserves additive shared values 9–14. | `live-migration-cluster-spec.md` §6, `chv-live-migration-v1` §4, `proto/controlplane/control-plane-node.proto` |
| Lease/standby mechanics | The CP owns `volume_lease` transactions; destination activates `E+1` only through CP-internal activation, never an agent RPC; destination opens volumes `standby=true` with no `VolumeLeaseGrant` after a `handoff_prepare` ticket check; promotion happens on a post-activation write acquire. Legacy agent reconciliation enforces prepared/handed-off hints and blocks start. | `live-migration-cluster-spec.md` §5.6, `crates/chv-agent-core/src/reconcile.rs`, `daemon_clients.rs`, `chv-controlplane-service/src/migration_shared.rs` |
| Core-managed drain | CP `drain_node` refuses `DRAIN_BLOCKED` when workloads may run and `allow_workload_stop=false`; `allow_workload_stop=true` journals `StopVm`, not migration. `enter_maintenance` refuses `DRAIN_BLOCKED` with running workloads unless `force` with a non-empty reason. The core-managed observe-only agent reconciler requests no migrations, holds `Draining` while desired-Running/undecodable fragments remain, and emits `drain_blocked`. | `crates/chv-controlplane-service/src/lifecycle.rs`, `crates/chv-agent-core/src/reconcile.rs` |
| E08 precedent | E08 offline local→NFS volume migration is a CP-journaled storage carrier: CP owns the `MigrateVolume` operation, `volume_migrations`, and destination lease; the agent relays stord copy/commit/close/reap. No Core-native byte-copy operation kind is claimed. | `docs/specs/ops/legacy-authority-retirement.md` §1 executable disposition table; `0103_volume_migrations.sql` |

## 3. Decision: layered operation and authority model

### 3.1 Decision

Core-managed shared-storage migration uses a **layered model**:

1. **Core-native node-local migration operation family** in the existing
   CellHV Core operation journal/executor. Each participating agent node runs a
   Core journaled migration operation for its local role (source or
   destination), with a durable node-local migration record and source-intent
   fence. The operation drives node-local VMM/lease/standby/receiver effects
   through the one Core executor.
2. **CP-journaled cluster migration carrier** remains the cluster record and
   coordinator: CP owns the `migrations` row, preflight aggregation, placement
   generation, handoff-ticket transaction and activation, send-invoked and
   cutover evidence, placement commit, reaper policy, operator surface, and
   drain/re-home plan. The CP orchestrates the two Core operations over
   ADR-029 mTLS dispatch/observation.

The CP carrier is **not** a second VM operation engine. It is cluster
coordination that submits, observes, and reconciles node-local Core operations.
The node-local Core operation is **not** a cluster placement authority. It
cannot choose a destination, commit placement, hold CP tickets, or activate
`E+1`.

### 3.2 Alternatives rejected

| Alternative | Why rejected |
|---|---|
| **Core-only migration** | Core is node-local authority. It does not own cluster membership/health, destination selection, placement generation, the CP `volume_lease` ticket transaction, migration rows, operator APIs/audit, or the reaper. Moving those into each agent would create a peer RPC/placement authority and duplicate ADR-029/ADR-033 cluster responsibilities. |
| **CP-only shared carrier** (bare E08-style relay) | E08's precedent is narrow: the byte-copy loop stays entirely in stord and the agent relays stord operations under a CP-owned lease; no Core-native byte-copy kind is claimed. VM migration controls VMM create/standby, source pause/quiesce, receiver/listener lifecycle, guest start/resume authority, and durable source-intent fencing. In core-managed mode the Core runtime is the sole effector and the reconciler is observe-only; a CP-only lane would either require the legacy mutation reconciler (forbidden authority bypass) or create a parallel operation/lifecycle engine, violating ADR-016's single Core authority/engine and single-writer rule. |
| **New separate migration engine/daemon** | ADR-016 forbids a parallel `cellhvd`/operation engine/VM process owner. Migration must use the existing Core journal, claims, executor, and `send_migration`/`receive_migration` primitives. |

This decision is consistent with ADR-016 (one Core authority/engine),
ADR-029 (mTLS node dispatch), and ADR-033 (CP owns cutover protocol/lease
ordering; agents perform local migration). It also preserves the E08
disposition: E08 remains a CP-journaled storage relay and is not a precedent
for bypassing Core VM authority.

### 3.3 Ownership matrix

| Concern | Sole owner | Durable authority | Notes |
|---|---|---|---|
| Cluster placement and `expected_placement_generation` | CP | CP placement/VM store | Core only validates against the command it was dispatched. |
| Migration request/preflight decision, `mode`, plan, phase, refusal report | CP | CP `migrations` row (`0038` + `0085`/`0086`/`0087`) | Preflight is read-only; no VM/volume/agent side effect before admission. |
| `handoff_prepared(E+1)`, ticket ownership, activation, promotion | CP; stord witness is forensic | CP `volume_lease` transaction (`handoff_operation_id`), agent-side ticket enforcement, stord witness | No agent-facing activation RPC. Activation stays CP-internal; destination observes/promotes via write acquire. |
| Node-local migration operation acceptance, replay, claims, execution outcome | Core | Core `operations` journal + additive Core migration storage (**proposed**) | One journal and executor; no CP-written Core state. |
| Source `migration_intent` and no-auto-resume fence | Core (node-local) | Additive Core store marker (**proposed**); legacy NodeCache projection is read-only display | Must be durable before `send_migration`; blocks automatic/start paths and survives agent restart. |
| Destination standby create/no-write open and receiver | Core executor (agent) under CP ticket grant | Core migration record; stord witness | Must not boot the guest or present a write grant before activation. |
| Cloud Hypervisor memory transfer | Agent runtime | Reuse existing `send_migration`/`receive_migration` | Do not reimplement CH migration. |
| CP orchestration, reaper, orphan cleanup, operator status | CP | CP `migrations`, operations, audit | `migration_shared.rs`, `migration.rs`, `migration_reaper.rs`, `lifecycle.rs`. |
| Drain/re-home plan and node membership | CP | CP drain intent + additive re-home plan records (**proposed**) | Agent reconciler never initiates migration in core-managed mode. |
| Volume backing files and write authority | stord witness + CP lease | `volume_lease` + stord witness | Source backing files are never deleted by migration. |

### 3.4 Additive operation, durable, proto, and API boundaries (proposed)

All items below are proposals for P7-3..P7-6; none is present today. They are
additive only: never edit shipped migrations, never reuse proto tags, never
hand-edit `gen/rust`, and never create a second journal.

**Core operation kinds/commands.** Add a small VM-subject migration family to
CellHV Core:

- `OperationKind::MigrateVm` / `MutationCommand::MigrateVm` carrying a
  role discriminator (`source` or `destination`) plus: `migration_id`, VM id,
  peer node id, migration mode (`shared_storage_memory` only for this family),
  `expected_placement_generation`, the CP-committed handoff epoch (`E+1`), and
  the validated destination receiver address (for the destination role; the
  source role receives the validated URL). The command is validated and
  fingerprinted like every Core command; it does not mutate VM desired state or
  resource version (VM-subject journal-only commands have precedent in
  `RestoreSnapshot`).
- `OperationKind::CancelMigration` / `MutationCommand::CancelMigration` (or an
  equivalent journaled cancellation-control record if maintainers choose the
  separate-control form; see §9). It is idempotent, performs no hypervisor
  effect itself, and writes a durable cancellation request consumed at the safe
  point by the matching `MigrateVm` operation. If modeled as an operation kind,
  it is explicitly exempt from the one-effect-per-VM overlap rule only because
  it never issues an external VM effect; its sole effect is the durable cancel
  marker, and it must not enable a second concurrent migration effect.
- Each node-local role gets a stable Core operation id derived from
  `(migration_id, role)` (or another documented deterministic binding) so a
  replay returns the original acceptance and a different payload under the same
  key fails conflict. The CP records the role-to-operation binding on the
  migration row.

**Core durable storage.** Add one additive Core store migration (next number
after `0014`; actual filename owned by the implementation PR, immutable pin
updated through the normal migration process) for a node-local migration
record, keyed by `(migration_id, role)` and unique-active per VM where needed:

- role/side, operation id, VM id, peer node id, CP placement generation,
  handoff epoch, durable local phase/progress marker;
- source-only durable `intent_recorded_at` and `send_invoked_at`-equivalent
  local marker, with the intent row queryable by `vm_id` and unresolved state;
- destination receiver address/readiness marker, receive completion/cutover
  observation, activation/promotion observation, and terminal refusal details;
- enough state to classify restart as pre-send, send-invoked/ambiguous, or
  post-cutover without relying on process memory or the legacy `NodeCache`.

The Core journal entry remains the operation record; this table is the
migration-specific durable state consulted atomically by the executor and
start/recovery fences. It is not a second operation journal.

**Additive CP schema.** Additive CP migrations link the migration row to the
Core operations (for example source/destination Core operation ids and an
explicit orchestration-lane/authority marker on new rows) and add a durable
re-home plan/entry table (plan id, node id, per-VM action, target node,
refusal code, migration id, state, attempt/audit metadata). Existing rows keep
`NULL`/default legacy interpretation; a row with an unknown lane/mode is
refused on downgrade, never reinterpreted.

**Additive proto.** Add `CoreOperationKind` values for the migration family
(next free values after 10) so the CP can observe node-local operation status
through the existing Core observation surface. Add only the fields needed for
CP↔agent role dispatch/observation and progress/refusal mapping; any new field
is additive with compatibility notes. Existing `MigrateVmRequest`,
`CancelMigrationRequest`, `MigrationConfig.mode`, `MigrationProgress`, and
`MigrationPhase` shared values 9–14 are reused where possible. No new public
migrate route is invented.

**Agent/runtime boundaries.**

- `cellhv-core-types`: new kinds/commands, validation, `lock_subjects` (VM
  subject; cancellation control never adds a VM effect), canonical
  fingerprinting.
- `cellhv-core-store` / `cellhv-core-operations`: durable migration record,
  acceptance/replay, intent/fence queries, status mapping, restart
  classification, cancellation marker, operator evidence resolution.
- `cellhv-core-executor`: execution arms for `MigrateVm`/cancel control;
  migration failure mapping that preserves the normative contract code (for
  example via additive `RuntimeFailure` variants or a closed allowlist mapping
  in `chv-errors`/Core ack) without changing existing `RuntimeFailure::code()`
  meanings; ambiguous post-send outcomes must surface as `Ambiguous`/
  `InspectRequired`, not as a retryable failure.
- `chv-agent-runtime-ch` (`core_runtime.rs`, reusing `process.rs` primitives):
  source sends via existing `send_migration`; destination creates the standby
  through the controlled runtime path (serial off, no boot, standby volume
  opens) and runs existing `receive_migration`; no CH protocol fork.
- `chv-agent-core`: core-managed composition, lease/prepared-ticket/intent
  fence oracle for start-family and automatic recovery, and core-routed
  `migrate_vm`/`cancel_migration` handlers.
- `chv-controlplane-service`: `migration_shared.rs`/`migration.rs` core-managed
  orchestration, observation/recovery/reaper, and `lifecycle.rs` drain/re-home
  plan. `chv-errors` carries contract codes as today.

### 3.5 Phase and progress mapping

The CP row remains the operator-visible state machine of
`chv-live-migration-v1` §4. The node-local Core states are mapped to it as
follows (this mapping is normative for P7-3/P7-5):

| CP phase | CP durable action | Destination Core `MigrateVm` | Source Core `MigrateVm` | Required evidence before leaving |
|---|---|---|---|---|
| `Pending` / `PreflightPassed` | Read-only preflight across both nodes, generation/mode/network checks before journaling; admission transaction creates the one-active row and selected plan. | Not yet dispatched; destination acceptance and dispatch occur only after the CP commits `handoff_prepared(E+1)` for every attached volume. | Not yet dispatched. | Preflight clean; no ticket/standby/send side effect on refusal. |
| `Prepared` | Commit `handoff_prepared(E+1)` for every volume atomically; destination dispatch. | `Accepted`/`Running`: create standby definition/tap, verify ticket, open volumes `standby=true` no grant, bind receiver at validated address. | Not yet dispatched; no intent/send marker. | Destination standby exists and receiver URL ack validates against the approved migration endpoint. |
| `Transferring` | Persist CP `send_invoked_at`; dispatch source; CP/local markers prove no second send. | `Running`: receiver waiting for final state. | `Running`: durable local `migration_intent` committed, local send marker committed, then `send_migration` invoked once on the running VM. | Source intent and send-invoked markers exist; progress is truthful; no pre-pause. |
| `Cutover` | Record `cutover_at` from proven successful send/destination completion evidence (not a source-only ambiguous error). | `Running`: receive complete, destination VMM running (guest resumed by CH), activation not assumed yet. | `Succeeded` at cutover proof (or non-terminal until send outcome proven); source quiesced/stopped, intent retained. | Successful send proof; source has stopped writing; destination is the only running writer; source never resumed. |
| `Activating` | CP-internal `activate(destination, E+1)` within 60 s; wait destination promotion/held evidence. | `Running`: observe activation by retrying write acquire, promote ticket at `E+1`; confirm running/healthy. | Terminal at cutover proof; never resumed. | CP activation committed and destination observed held/promoted (or activation failure → `NeedsAttention`). |
| `Completed` | Atomically commit placement at destination + CP row `Completed` only after activation/observed authority. | `Succeeded` after receive + running + activation observation/promotion. | `Succeeded`. | Placement committed and E+1 active/held; source retained intent/cleanup as required (intent may remain until explicit resolution/delete? See below). |
| `Failed` (and preflight refusal before journaling) | Terminal preflight/validation refusal before any side effect (per contract, refusal is terminal). | Not accepted or terminal `Failed`/`Unsupported` with contract code, no standby left. | Not accepted or terminal `Failed` with contract code, no intent. | No VM/volume side effect; tickets unchanged. |
| `RolledBack` | Pre-send failure proven: source still runs and never entered send; delete/vacate destination standby, release prepared tickets, clear intent only after proof. | Cancelled/cleaned; ticket released by CP. | Pre-send refusal/failure; intent cleared only under ADR-033 §5 rule 3 (typed `MigrationSourceResumed`/proof source still writer). | No destination writer; source still E; no send marker/local intent. |
| `NeedsAttention` | Post-send/ambiguous failure, activation timeout, commit failure, or reaper/stall ambiguity; `reaper_resume_state=blocked`; no auto rollback/retry/resume. | Remains `Running`/`InspectRequired`/terminal evidence as appropriate; never auto-retried; operator inspect. | Intent retained; source never resumed; operation outcome/evidence frozen for inspect. | Alert/incident; operator runbook; forward completion only if safe and explicit. |

Progress reporting reuses the existing contract metrics/logs and progress
surface. Source/destination local phase markers are projected into the CP
`migrations` progress fields; percentages are never used as blackout
measurement. A Core operation's `Accepted` means no effect was claimed;
`Running` means the local effect is in flight; `Succeeded` means the local
role's required side effect was proven; `Failed` is allowed only for a
terminal, provably pre-send/no-receiver-refusal outcome or deterministic typed
refusal; `InspectRequired`/`Ambiguous` means the outcome is unknown and must
map to CP `NeedsAttention`/reaper stall handling, never to automatic retry or
source resume.

A `MigrateVm` Core effect remains `Running` for the duration of its node-local
transfer/activation wait and therefore holds that VM's single-writer lock and
one executor concurrency slot until it reaches a terminal/inspect state. This
is intended (no same-VM Core effect may overlap migration), and P7-3/P7-5 must
account for migration concurrency in executor/queue capacity and host
migration limits. It must not be implemented as a fire-and-forget task that
returns `Succeeded` before the node-local side effect is proven.

## 4. Safety invariants and enforcement mapping

The normative rules remain `chv-live-migration-v1` §4 rules 5–10,
`live-migration-cluster-spec.md` §5.6, and ADR-033 §5–§7. Each safety property
must have one authoritative enforcement point plus defense-in-depth checks:

| Invariant | Primary enforcement | Core-managed enforcement/tests required in P7-3..P7-5 | Failure handling |
|---|---|---|---|
| **Standby no-write open** | CP commits `handoff_prepared(E+1)` before destination contact; destination verifies its own `AcquireVolumeLease(handoff_prepare)` ticket names this node/destination/operation; opens volumes `standby=true` with **no** `VolumeLeaseGrant`; stord requires readable `held`/`handoff_prepared` witness and leaves `held@E` untouched. | Core destination `MigrateVm` must perform the ticket verification and standby open through the runtime/stord path, never via ordinary `CreateVm` boot or a write grant. Prepared hint/standby state must be visible to the Core start-family fence (not only legacy `NodeCache`). | Refuse typed before any write; destination create failure before send rolls back and releases ticket/standby. |
| **`handoff_prepared(E+1)` / activation** | CP-only transaction in `volume_lease`; activation is CP-internal, no agent-facing activation RPC; destination observes activation via write acquire and promotes once to `held@E+1`; CP does not mark `Completed` before activation. | Core destination operation waits/observes activation/promotion; it must not write `E+1`, start the guest, or self-promote before CP activation. CP notification/observation uses existing Core status surface, not a new activation RPC. | Activation missing within 60 s → `MIGRATION_ACTIVATION_FAILED` (`NeedsAttention`), no rollback/resume. |
| **Source write authority until cutover** | Source retains `E`; destination standby has no boot and no write grant; CP refuses a second prepared handoff. | Source Core operation leaves source the writer until successful `send_migration`; no pre-pause; no destination start effect before activation. | Pre-send failure rolls back while source still `Running` and authoritative. |
| **Durable send-invoked marker** | CP persists `send_invoked_at` before dispatching source; an already-set marker refuses a second dispatch. | Core source persists its local durable marker/intent and commits before invoking `send_migration`. If marker write fails, no send. Replay/restart sees already-set marker and refuses a second send. | Already set → `MIGRATION_CUTOVER_UNKNOWN`, `NeedsAttention`, never resend. |
| **Never resume source after `send_migration`** | Contract §4 rule 7/ADR-033 §5; CP never dispatches source resume after marker; reaper excludes rows with `send_invoked_at`. | Core durable source intent must survive restart and block automatic create/start/reboot/resume/recovery; attach start-family executor path must fail closed when intent is unresolved after send. Explicit operator recovery is limited to forward completion, deletion, backup/restore, or other actions that preserve no-source-resume and obey the lease authority; no automatic or explicit path may start/resume the source after a send/unknown outcome. Any source-resume exception would require an ADR-033/contract change, not an implementation override. | Ambiguous/post-send failure → `NeedsAttention`/`InspectRequired`; source stays stopped; operator inspect. |
| **No second writer** | CP one-active-migration index; `volume_lease` handoff transaction; stord lease witness; destination standby no-write; source quiesced at cutover; single-writer Core executor per VM. | Core executor's per-VM lock serializes migration with other VM effects; all Core create/start/reboot/resume paths consult migration intent/prepared-ticket fence in addition to the existing durable lease fence; destination conflict check refuses a live same-id VM. | Refuse/conflict before side effect; split-VM incident detection remains CP/reaper/operator path, never auto-resume. |
| **`NeedsAttention` / blocked resume** | CP terminal `NeedsAttention`; `reaper_resume_state=blocked` (existing shared path); no auto rollback/retry/resume; operator runbook. | Core outcome `InspectRequired`/`Ambiguous` quarantines the VM's subject and blocks further Core effects until operator resolution with evidence. Resolving an inspection never authorizes source resume after send. | Alert on post-cutover `NeedsAttention`; destination running unactivated is an incident. |
| **Cancel before/after send** | CP cancel tombstone/cancel request scoped to dispatch; before send rollback deletes destination/releases tickets; after send (including after durable destination `receiver_ready_at`) cancel only requests safe stop/forward completion, never rollback/resume; in-flight CH task is not force-dropped. | Core cancel is idempotent; `null`/unknown task counts as already absent; cancellation marker is consumed at safe points; executor/task cancellation must not clear intent or make post-send source startable; destination rollback/refusal is forbidden once `receiver_ready_at` is durable. Bounded stop confirmation mirrors existing agent behavior. | Pre-send → `RolledBack`; post-send / post-receiver-ready → `NeedsAttention`/forward only. |
| **Reaper / stall** | CP reaper keys on durable progress/`updated_at` and cutover/send markers; pre-send stale shared rows release tickets and clean standby; post-send/unknown rows go to `NeedsAttention`/blocked, never rollback; agent cancels queued durably; no auto retry of deterministic refusals. | Core operations expose status/progress so CP can distinguish in-flight from stalled; restart produces `InspectRequired`; CP reaper/cancel must not assume a Core task was force-dropped; operator resolution is explicit. | Bounded cleanup retries; alert on stuck rows; no source resume after send. |
| **Idempotency / fencing / placement conflicts** | CP `operation_id` keys migration row; changed payload under same key → conflict; one active row per VM; `expected_placement_generation` fence; placement commit atomic with `Completed`; migration rows with unknown mode/lane refused on downgrade. | Core `(scope,key)` replay returns original acceptance; same key different fingerprint ≠ replay; expected version/generation/authority mismatch refuses before side effect; duplicate role operation cannot start a second send/receive/standby; stale attempt tokens cannot finish another attempt. | Existing contract codes only: `MIGRATION_IN_PROGRESS`, `MIGRATION_PRECONDITION_FAILED`, `MIGRATION_LEASE_CONFLICT`, `MIGRATION_DEST_CONFLICT`, `CONFLICT` family; no invented refusal code. |
| **Typed refusals / network isolation / native TLS** | Normative registry `chv-live-migration-v1` §5.1/§5.2; `MIGRATION_NETWORK_UNISOLATED` is unconditional and has no toggle; for `tcp:`, ADR-056 (implemented in #1246; unqualified) additionally requires native mTLS `tls_dir` material and fail-closed `MIGRATION_TLS_*` preflight; preflight refused before journaling; deterministic refusals are terminal. | Core preflight/executor re-validates every applicable refusal with fresh local state (including O_DIRECT proof, receiver URL bind/validation, standby/ticket authority, destination conflict, and for `tcp:` migration-TLS capability/CA/material/expiry/trust/SAN) and preserves the contract code through Core results/`chv-errors`; unknown mode/unsupported capability fails closed. | Deterministic refusal → terminal `Failed`/`Refused` before side effect (or contract-allowed post-preflight `NeedsAttention` when agent contradicts CP spec); reaper never retries it; no plaintext fallback or TLS-error-string source resume. |
| **No legacy downgrade / mixed version** | Contract §7 rule 2/5; explicit mode required; `migration.live` remains fenced on legacy; CP must not silently fall back to `local_precopy`/legacy replay when Core path is unavailable. | Capability/authority mismatch refuses typed before dispatch; core-managed `migrate_vm`/`cancel_migration` route only to Core; legacy handlers unchanged for explicit legacy nodes; core-managed rows are linked to Core operation identity and are refused on unsupported downgrade. | Fail closed; no silent lane entry or downgrade. |

The network-isolation check is unconditional as specified in
[`live-migration-cluster-spec.md`](live-migration-cluster-spec.md) §5.7:
CP config `[migration] network_cidr` unset refuses every shared migration with
`MIGRATION_NETWORK_UNISOLATED`; agent `[migration] advertise_address` is
explicit, not derived from management/public interfaces; preflight refuses
unset/outside-CIDR/same/management addresses; the destination receiver binds
exactly that address and the URL port is in the approved receiver pool. The
Core path must reproduce these checks at agent preflight; it must not introduce
a bypass or toggle. For `tcp:`, ADR-056 adds native mTLS as a second mandatory
control: the Core path must also reproduce the migration-TLS capability, CA
trust, identity/SAN/expiry/revocation preflight and confined per-migration
`tls_dir` materialization before source `migration_intent`/send and before
destination standby create/receive; failure refuses before side effects with
the contract §5.1 `MIGRATION_TLS_*` codes. `unix:` same-node migration is
unchanged.

## 5. Cancellation, restart, and recovery

### 5.1 Cancellation

- **Before `send_migration` invocation / before CP `send_invoked_at`:** CP cancel
  is rollback-safe. The CP stops the pre-send plan, asks the destination Core
  operation to cancel/clean its standby and receiver, releases only that
  migration's prepared tickets, and leaves the source running as writer `E`.
  Source intent is cleared only when the source proves it never sent or
  returns the typed `MigrationSourceResumed` signal (existing ADR-033 rule);
  otherwise it stays unresolved and blocks automatic start.
  Controlled destination staging cleanup tombstones only the exact
  staging-owned VM row and records `cleaned` staging provenance; it must keep
  the VM's attachment projection rows (storage, network, and media) unchanged
  because the preserved `definition_json` still references them and startup
  validation requires exact agreement. Staging revival atomically replaces the
  projection with the revived definition's rows. Additive Core migration
  `0021_repair_cleaned_staging_attachments.sql` validates and repairs only
  exact cleaned staging rows that are still soft-deleted tombstones at
  `cleaned_vm_version` with matching full staging/tombstone provenance left by
  earlier builds that deleted those rows, inserting only missing rows from
  `definition_json` and failing closed (rolling back) on malformed
  still-tombstoned targets. Cleaned staging rows whose VM row was revived, is
  live, or has advanced to a different version are historical: migration 0021
  neither validates nor modifies them, and runtime observation/acceptance
  continues to enforce their provenance.
- **After `send_invoked_at` or local send marker:** cancellation is **not**
  rollback. The CP records the cancel request, does not resume/restart/delete
  the source, does not release/rewrite `E+1` if activation occurred, and does
  not delete a destination that may be the running guest. The migration
  converges to `NeedsAttention` (or forward completes if send/activation
  already succeeded). Core cancel requests are idempotent; an agent
  `not_tracked` response counts as success; an in-flight Cloud Hypervisor
  transfer task is not force-dropped; bounded stop confirmation applies only
  where the destination/source is proven not to be the active guest.
- **After durable destination `receiver_ready_at`:** that completion ACK
  authorizes source dispatch, so cancellation/refusal/rollback is no longer
  provably pre-send even before `receive_started_at` is durable. The
  destination consumes a pending cancellation as `NeedsAttention`, converges to
  `NeedsAttention`/`MIGRATION_CUTOVER_UNKNOWN`, and must not clean up its
  standby VMM/volumes, release prepared tickets, or record
  `RolledBack`/`Refused`. Replay from a durable `receiver_ready_at` with no
  `receive_started_at` fails closed the same way.
- Cancel tombstone/request identity must be scoped to the dispatch instant so
  a stale cancel cannot cancel a later logical attempt that reuses an
  operation id (the E09 lab found and fixed this legacy issue; Core must not
  regress it).

### 5.2 Restart and crash recovery matrix

| Event / point | Required behavior |
|---|---|
| **CP restart before `send_invoked_at`** | CP startup re-reads the durable row and Core operation statuses. If no send marker/local unresolved intent exists and both nodes are reachable and prove the source still runs/never sent, rollback cleanup/release tickets and record `RolledBack`; if confirmation is missing, do not resume source/guard blindly — park as `NeedsAttention`/blocked for operator. If tickets were committed but destination standby create is incomplete, clean or keep tickets until the cleanup operation proves it is safe; never leak a live ticket without bounded cleanup. |
| **CP restart after `send_invoked_at`, before cutover proof** | Never dispatch a second send and never rollback/resume source. Query source/destination Core outcomes. If proven pre-send non-invocation? The marker says may have sent; retain `NeedsAttention` unless forward proof of successful cutover exists. Use bounded reaper/operator resolution. |
| **CP restart after cutover, during `Activating`/before `Completed`** | Forward recovery only: re-run idempotent CP activation `E+1`, tolerate already-promoted ticket, wait for held evidence, verify destination running, commit placement + `Completed` atomically. Any missing ticket, fenced/suspect lease, or activation timeout → `NeedsAttention`, never rollback or source resume. |
| **CP restart after placement commit but before response** | Replay returns the same migration/placement outcome; no second activation/migration side effect; source intent cleanup remains governed by post-send rules. |
| **Agent SIGKILL on source before send** | Operation restart classification produces `InspectRequired` after crash unless the durable marker proves no send side effect occurred. If marker/intent is absent and CP/source prove source still `Running` and never sent, pre-send rollback is safe; otherwise fail closed to `NeedsAttention`. |
| **Agent SIGKILL on source after send / unknown** | Durable local intent and send marker survive in Core store. Start/recovery/automatic reconciler must refuse to resume/restart source. CP maps to `NeedsAttention`/blocked unless destination completion/activation proves successful cutover and forward completion is safe. Operator resolution requires evidence and never resumes source. |
| **Agent SIGKILL on destination pre-cutover** | Standby/receiver is partial or gone. If source provably never sent, CP rolls back, releases prepared tickets, cleans destination leftovers (bounded); destination Core operation resolves via inspect/cleanup. If source may have sent, post-send rule applies: no rollback/resume, forward only if possible or `NeedsAttention`. |
| **Agent SIGKILL on destination post-cutover** | Destination may already have resumed the guest. Prepared ticket hints and Core migration fence must prevent automatic boot/restart before activation; after restart Core operation is `InspectRequired` and CP recovery may forward-activate/commit only on safe evidence; otherwise `NeedsAttention` and operator inspect. Never resume source. |
| **Ambiguous post-send outcome / timeout** | No automatic retry, no rollback, no source resume. CP records `NeedsAttention` (with `MIGRATION_CUTOVER_UNKNOWN` where applicable) and `reaper_resume_state=blocked`; Core leaves operation `InspectRequired`/quarantined; destination-running-without-activation is an incident alert; operator runbook inspects destination/placement and uses forward completion or backup restore. |
| **Reaper stall** | Reuses `migration_reaper.rs`: stalls are detected by lack of durable progress, not total runtime. Pre-send stale shared rows release stale tickets and delete pre-send standby; post-send/unknown rows never roll back or resume; queued agent cancel is delivered to both agents and waits bounded confirmation; deterministic refusals are never retried. Core `Running` operations remain subject to executor/CP observation; a crashed process yields `InspectRequired`, not auto-retry. |
| **Orphaned standby/ticket cleanup** | Cleanup only touches tickets owned by a migration whose row is terminal/absent (`handoff_operation_id` ownership) and only when safe (pre-send or completed cleanup); a live attempt's ticket is never released. Standby deletion is pre-send/definitive-abort only; unknown/timeout destination state is never blindly deleted. Cleanup failures are bounded and surfaced/alerted; operator inspection can close orphaned stord sessions per the documented drill. |
| **Legacy/mixed-version downgrade** | New rows carry an explicit core-managed lane/authority plus Core operation identity; a newer CP mode/lane unknown to an older CP is refused, not reinterpreted. A core-managed node must fail closed when the agent lacks the Core migration capability; it must never silently use legacy `migrate_vm`/`local_precopy` or legacy desired-state replay. Legacy explicit nodes keep the existing fenced path until separate retirement. |

The durable local source intent is not cleared merely because the CP row
became terminal, because an agent restarted, or because an operator typed
`StartVm`; it is cleared only under the ADR-033 §5 rule 3 conditions (send
definitively failed with the typed source-resumed signal, this node is
explicitly chosen as destination for the VM, or VM deletion) or by an explicit
evidence-backed recovery that preserves no-source-resume and obeys the same
no-second-writer/lease rules. No explicit operator lifecycle action may
start/resume the source after a send or unknown outcome; any such exception
would require an ADR-033/contract change.

## 6. CP-driven drain and re-homing (issue #1050 row 6)

### 6.1 Current behavior to preserve/change explicitly

Today on core-managed nodes:

- `DrainNode` refuses `DRAIN_BLOCKED` when workloads may run and
  `allow_workload_stop=false`; with `allow_workload_stop=true` it journals
  `StopVm` for each workload and sets the drain intent. It is stop-based, not
  evacuation.
- `EnterMaintenance` refuses `DRAIN_BLOCKED` if workloads may run unless
  `force=true` with a non-empty reason; force records the reason and enters
  maintenance without stopping or migrating workloads.
- The agent's observe-only reconciler never requests migrations; it holds
  `Draining` while desired-Running/undecodable fragments remain and emits
  `drain_blocked`. Legacy mode's `DrainMigrateRequest` is unavailable in
  core-managed mode.
- The cluster contract/spec says drain evacutes only migratable VMs;
  non-migratable VMs block the drain with a typed per-VM report; the CP MUST
  NOT stop, delete, or silently migrate blocking VMs; `allow_workload_stop`
  stays opt-in for explicit stop-and-evacuate; there is no automatic HA/VM
  failover.

### 6.2 Decided re-homing semantics

P7-6 implements an **explicit, bounded, CP-driven re-home plan** on the
approved migration path; it is not HA, auto-failover, or automatic evacuation
on health failure.

1. **Explicit trigger only.** Only an operator-requested `DrainNode` request
   on a core-managed node starts a re-home plan (matching
   `chv-cluster-api-v1` §6.2). No separate evacuation endpoint is required for
   P7-6; a future additive API may separate cordon and evacuation without
   changing this rule. Node health degradation, heartbeat loss, partition,
   `Degraded`, scheduling pause, or maintenance entry MUST NOT auto-start
   migration/failover.
2. **Per-VM preflight first.** For each VM that may run on the node, the plan
   evaluates migration eligibility with fresh source/destination observations
   and the normative preflight checks: shared-storage raw/O_DIRECT disks,
   shared memory, same export/path, bridged/access-VLAN networking,
   unconditional migration-network isolation, for `tcp:` native TLS
   capability/material/trust/validity (ADR-056), CPU baseline, destination
   capacity (`MIGRATION_DEST_CAPACITY`), destination schedulability/health/
   freshness, anti-affinity, dest conflict, active-migration/volume conflict,
   and local seed/unsupported devices. A VM that fails preflight is reported
   with its existing contract refusal code/placement refusal
   (`PLACEMENT_UNSATISFIABLE` where no candidate satisfies constraints) and is
   left running. No VM is stopped, deleted, or silently migrated as a fallback.
3. **Capacity and health refusal.** The CP selects/validates a destination
   candidate (or accepts an explicit operator target) that is `TenantReady`,
   healthy/fresh, has vCPU/memory/storage headroom, and satisfies placement
   constraints. Missing capacity, stale inventory, unreachable/unschedulable
   destination, source not reachable/healthy, or violated anti-affinity refuse
   that VM before journaling a migration. If capacity/CPU-baseline checks are
   not implemented in a given build, the re-home path must report that refusal
   unavailable/fail closed rather than guess (E09 evidence lists these as
   `E09-qual` gaps today). No automatic fallback to a weaker placement.
4. **Partial failure / bounded plan.** The plan is durable, level-triggered,
   and resumable across CP restart (`chv-cluster-api-v1` §6 rule 5). It re-derives per-VM
   progress from existing migration rows/Core operations; it never restarts a
   completed migration or retries a deterministic refusal. A successful VM
   stays completed at its destination; a pre-send failed/cancelled VM stays on
   the source (`RolledBack`); a post-send failure/unknown enters
   `NeedsAttention` and blocks the plan's node-empty goal while preserving
   no-source-resume. Once any VM on that node enters post-send
   `NeedsAttention`, the plan stops scheduling new VMs on that node; already
   in-flight independent migrations follow their own safe completion/cancel/
   `NeedsAttention` rules, and only an explicit operator action after
   inspection may resume scheduling. The plan never converges a failed
   post-send migration by rollback. Bounded timeouts, reaper, and cancel rules
   from the migration path apply to each attempt; the plan itself has explicit
   terminal states and no infinite retry loop.
5. **Drain/maintenance interaction.** On a core-managed node with running
   workloads:
   - `DrainNode` (explicit operator drain) requests a re-home plan for
     migratable, preflight-clean VMs and blocks new placement immediately
     (node enters/remains `Draining`). If migration capability/config/unprepared
     prerequisites are absent, it fails closed with `DRAIN_BLOCKED` and a
     truthful per-VM reason, not a legacy request. Non-migratable or
     preflight-refused VMs remain blocked entries; the node does not enter
     `Maintenance` automatically.
   - `allow_workload_stop=true` retains the existing explicit `StopVm`
     semantics for workloads that cannot be evacuated: the re-home plan still
     evacuates migratable, preflight-clean VMs, while non-migratable or
     preflight-blocked workloads (and all workloads when migration
     capability/config/prerequisites are absent) are stopped through the
     existing explicit stop path instead of blocking. The flag is never
     silently converted into migration, and migration never silently stops a
     VM; a post-send `NeedsAttention` migration is never auto-stopped or rolled
     back by the plan. No additive evacuation flag is required for P7-6.
   - `EnterMaintenance` with running/preflight-blocked workloads remains
     refused `DRAIN_BLOCKED` unless `force=true` with a non-empty reason;
     force records the audited reason but performs no migration/stop and must
     not hide or cancel a non-terminal migration/re-home plan (refuse force
     while a migration/re-home operation is active, or record/alert the
     remaining workload explicitly per P7-6; no silent cleanup).
   - Blocked drain never auto-cancels to `Cordoned`; operator cancel stops
     scheduling further evacuations (pre-send attempts cancel safely; post-send
     attempts stay `NeedsAttention`).
6. **No HA/auto-failover claim.** This plan only moves a VM while the source
   is reachable and migrating normally. It does not restart VMs on node death,
   split-brain, partition, or maintenance force; it does not guarantee
   evacuation completes. If a node dies or is unreachable, its VMs remain
   unavailable/failed over only by separate future work; this document claims
   no automatic recovery, no HA, and no self-healing.
7. **Operator/audit/observability.** The plan exposes truthful per-VM state
   (`Pending`, `Preflighting`, `Migrating`, `Completed`, `Blocked` with refusal
   code, `Failed`/`RolledBack`, `NeedsAttention`, `Cancelled`), destination
   node, migration id, and reason through the existing cluster drain/operator
   surface (BFF/CLI/UI changes only if required and truthful; no UI claim is
   made here). Audit records cover drain start/finish, maintenance entry/exit,
   placement override, and re-home decisions using the existing
   `audit_log`/`audit_outbox` pattern. Logs include `node_id`,
   `operation_id`/plan id, `vm_id`, `migration_id`, target node, refusal code,
   generation, and no secrets. Use only existing/proposed canonical metrics in
   the cluster contract (`chv_cluster_drain_duration_seconds{result}`,
   `chv_drain_blocked_vms{node_id}`, existing migration metrics/alerts); do not
   invent parallel metric names. Alerts surface blocked VMs, post-send
   `NeedsAttention`, and stalled plans.

**Bounded P7-6 preflight conventions and truthful limits.** Because
`DrainNode` writes `Draining` before re-home preflight/admission runs, the
strict P7-6 source gate allows `TenantReady` or `Draining` in desired and
observed state (healthy, fresh, active, explicit `core-managed` authority).
Source scheduling-paused is allowed because pausing scheduling blocks new
placement, not evacuation; the destination is not relaxed and must remain
`TenantReady`, healthy/fresh, schedulable, and never draining, cordoned,
scheduling-paused, or in maintenance. CPU-baseline compatibility uses the durable
`node_inventory.labels` JSON key `cpu_baseline` (a non-empty canonical token of
at most 128 ASCII characters from `[A-Za-z0-9._:+-]`) on fresh source and
destination inventory with exact equality; missing, non-string, empty,
malformed, or mismatched values refuse `MIGRATION_CPU_INCOMPATIBLE`, stale
inventory fails closed at the freshness gate, and compatibility is never
inferred from architecture, CPU count, empty capabilities, or missing labels.
This is a fail-closed CP P7-6 evidence convention, not resolution of the global
v1 CPU detection/masking open question, detection/masking support, or a
fleet/lab/homogeneous qualification claim; it adds no HA, auto-failover, E09,
or self-healing claim. The current schema/CP does not model or enforce a
host-pair concurrent-migration limit, and the CP has no destination-agent
tap/VM-definition inventory; destination staging/pre-create remains
authoritative and must still fail closed.

## 7. Migration-network isolation and native-TLS rationale

Cloud Hypervisor's migration stream uses ports `49152–49200`.
[ADR-056](../adr/056-migration-memory-stream-tls.md) (implemented in #1246;
unqualified) requires Cloud Hypervisor v53 native mTLS via `tls_dir` for every
`tcp:` stream with no unencrypted fallback; the adapter rejects a `tcp:`
send/receive without validated materialized `tls_dir` before any HTTP call.
Isolation remains a mandatory, unconditional control either way:
`MIGRATION_NETWORK_UNISOLATED` has no disable switch, no insecure override, and
no weakening in core-managed mode. TLS is additional confidentiality and
authentication, **not** a replacement for isolation.

- The CP requires an explicitly configured migration segment (`[migration]
  network_cidr`); unset refuses before journaling. The agent reports only its
  explicitly configured `[migration] advertise_address`; it is never derived
  from management/public addresses. Preflight refuses missing/outside-CIDR/
  duplicate/management addresses; the destination receiver binds exactly the
  advertised address and the approved receiver port range, never `0.0.0.0`.
  These checks exist in the legacy shared path (`migration_shared.rs`
  `shared_preflight`/`validate_receiver_url`); P7-3/P7-4/P7-5 must preserve
  them in the Core path at both CP and agent. ADR-056 binds the migration
  server leaf IP SAN to that same advertised address and adds fail-closed
  `MIGRATION_TLS_*` preflight refusal before journaling/`migration_intent`;
  no TLS field may relax the address/CIDR/bind checks.
- ADR-033 §7 (as amended by ADR-056) permits either a dedicated migration VLAN
  with no tenant or management access, or an operator-provided WireGuard/IPsec
  tunnel dedicated to migration traffic, **and** requires native mTLS for
  `tcp:` streams. The nested lab sets each node's advertise address to its
  `wg0` peer address inside `10.77.0.0/24`, so the CH stream traverses the
  operator WireGuard tunnel and passes the CP address/CIDR/receiver-URL checks.
  That existing lab lane predates ADR-056 and is plaintext under isolation; it
  is **lab evidence only**, not an encryption or general isolation proof. Any
  new `tcp:` lane uses the implemented fail-closed TLS path, but no nested-KVM
  packet-capture qualification has been recorded yet.
- The CP's configuration/address checks do not by themselves prove that a
  tunnel is dedicated or that a VLAN has no tenant/management access. The
  required independent transport-isolation proof (packet capture confined to
  the migration VLAN/tunnel, tenants cannot reach ports 49152–49200, no
  management path) is an E03/E09-qualification requirement. The three/five-node
  lanes and E09-qual still depend on the E03 VLAN environment (#865 remains
  open). The WireGuard tunnel does not remove that dependency. The #1246
  implementation provides preflight refusal before journaling/`migration_intent`,
  confined per-migration materialization/rotation isolation, and attributable
  handshake failure handling, but nested-KVM packet capture showing TLS records
  and no plaintext guest memory has not been recorded. Until that evidence is
  reviewed, this design does not claim encrypted migration qualification;
  `unix:` same-node migration and the stord disk channel are unchanged.

## 8. Implementation and test slicing (P7-3..P7-6)

All implementation slices must follow the repository rules: additive
migrations only (never edit shipped migrations; update the immutable migration
pin only through the normal process), never hand-edit `/gen/rust`, regenerate
via the normal proto build, typed errors through `chv-errors`, no panics in
service code, `tracing` logging, high-risk PR disclosure per `CONTRIBUTING.md`
with linked verification evidence, independent review to `NO FINDINGS`, and
fresh green CI on the exact PR head. Documentation/design claims here do not
substitute for tests or runtime evidence.

### P7-3 — Core migration operation/executor substrate

**Packages/files:** `proto/controlplane/control-plane-node.proto` (proposed
additive values/fields only), `crates/cellhv-core-types` (kinds/commands/
validation/fingerprint/locks), `crates/cellhv-core-store` (additive migration
after `0014`, durable record/intent/fence queries), `crates/cellhv-core-operations`
(acceptance/replay/status/restart/cancel marker), `crates/cellhv-core-executor`
(execution arms, failure mapping, cancellation/`InspectRequired`/quarantine,
capacity/lock behavior), `crates/chv-agent-runtime-ch` (`core_runtime.rs` hook
invoking existing `process.rs` `send_migration`/`receive_migration`, standby
create/open path), `crates/chv-agent-core` (fence oracle/composition), and
`crates/chv-errors` (contract-code preservation without inventing codes).

**Required tests:** acceptance/replay with same key/fingerprint and
conflicting payload; expected generation/placement/authority fences; no side
effect before claim; source intent persisted before send and refusing
Start/Resume/Reboot/Create/automatic recovery when unresolved; pre-send
rollback; post-send unknown → `Ambiguous`/`InspectRequired`/`NeedsAttention`
(never retry/resume); cancel idempotency and pre-/post-send behavior; restart
and CP/agent restart no-source-resume; standby no-write/ticket check and
activation not observable before CP activation; destination conflict; executor
single-writer lock across source/destination role; migration failure code
fidelity. Run `cargo check/test/clippy` for affected packages, workspace
build for proto regeneration, `buf lint`/`buf breaking`, migration uniqueness
and immutability checks.

### P7-4 — Core-managed agent migration/cancel parity

**Packages/files:** `crates/chv-agent-core/src/agent_server.rs` (replace the
core-managed `unimplemented` refusals for `migrate_vm`/`cancel_migration` with
Core-routed paths; retain legacy handlers unchanged for explicit `legacy`),
`crates/chv-agent-core/src/migration.rs` (reuse/adapt send/receive/cancel
primitives and intent bridge, no legacy behavior regression),
`crates/chv-agent-core/src/reconcile.rs`/`cache.rs` (read-only projection of
Core migration/prepared-hint fence; no legacy NodeCache authority),
`crates/chv-agent-core/src/daemon_clients.rs`/`resources.rs` if ticket/lease
plumbing is needed, and `crates/chv-agent-runtime-ch` standby/runtime hooks.
Additive proto only if required; capability advertisement/version negotiation
must fail closed.

**Required tests:** core-managed source/destination shared migration success
with existing CH primitives; preflight refusal codes (including O_DIRECT,
receiver URL, network isolation, destination conflict, unhealthy/not-running);
standby no-write and boot refusal; activation promotion; replay/cancel;
source/destination SIGKILL/restart ambiguity; unresolved intent blocking start
and recovery; legacy explicit-mode regression; capability missing/unknown-mode/
authority-mismatch refusal with no silent downgrade to pause-first/legacy;
no source resume after send. Update row 8/9 executable disposition notes and
retirement row 5 truthfully with linked tests; keep #1050 open.

### P7-5 — CP core-managed shared-storage orchestration

**Packages/files:** `crates/chv-controlplane-service/src/migration_shared.rs`
(add core-managed orchestration branch submitting/observing Core operations,
ticket/standby/receiver ack validation, send marker, source dispatch, cutover,
activation, lease promotion, placement commit; preserve legacy branch),
`migration.rs` (observation/forward recovery/placement helper reuse),
`migration_reaper.rs` (stall/agent cancel/blocked resume/orphan cleanup for
Core rows), `orchestrator.rs` (Core dispatch/observation and lane selection),
`crates/chv-controlplane-store` and additive CP migration after `0103` (Core
operation links/lane/plan tables), plus BFF/CLI status/refusal mapping for the
existing migration surface if needed.

**Required tests:** shared migration tests run for both legacy and
core-managed authority where behavior differs; synchronous preflight refusal
journals nothing; idempotent replay; CP restart between `Prepared` /
`Transferring` / post-send / `Activating` / placement commit; destination
failure pre-cutover and source send failure/unknown; cancel before/after send;
reaper stall and blocked resume; orphaned ticket/standby cleanup; placement
conflict/stale generation; no accepted-without-dispatch truth gap; no silent
legacy lane entry; existing legacy tests remain green. High-risk disclosure and
linked tests in PR.

### P7-6 — CP-driven core-managed drain and re-homing

**Packages/files:** `crates/chv-controlplane-service/src/lifecycle.rs`
(`drain_node`/`enter_maintenance` core-managed semantics with running
workloads, explicit plan creation, force/reason audit, no migration in flight
masking), a new bounded re-home module/service in the control-plane crate (or
bounded additions in lifecycle/orchestrator), CP store additive plan table
migration after the previous head, BFF/CLI/UI only if needed for truthful
operator status, and docs/runbook updates. Use existing canonical metrics/
audit patterns.

**Required tests:** drain admission with no workloads; workloads with
migratable plan; non-migratable/preflight-refused VM blocks with typed per-VM
reason and remains running; capacity/health/placement refusal; evacuation
success; partial failure (completed, pre-send rolled back, post-send
`NeedsAttention`); cancellation before/after send; CP restart/reaper
convergence; no auto-evacuation on node health failure/unreachable; maintenance
block/force+reason behavior; audit/observability output; no HA/auto-failover
claim. Update retirement row 6 only after linked code/test evidence exists (not
in P7-2).

### Validation and evidence boundaries

P7-2 itself validates only documentation (`make docs-check`, link checks,
`git diff --check`). Subsequent slices run targeted package checks first, then
the repository gates listed in the Phase 7 plan §5, migration checks for every
additive migration, proto lint/breaking checks when proto changes, and full
workspace/UI gates before merge. High-risk disclosure is required for guest
state/data-path, lifecycle/authority, lease/standby, storage-path, proto, and
migration changes.

Any P7-7 lab evidence must run on exact reviewed/merged commits with recorded
artifact hashes, honest pass/fail/gap tables, and explicit non-claims. Prior E09
lab evidence was a two-node `authority_mode=legacy` lane; it does not prove
core-managed migration. This phase does not claim E09-qual, 3/5-node or
100-run results, blackout SLO, split-VM scale, HA/auto-failover, production
readiness, or legacy deletion.

## 9. Decided design vs. open maintainer rulings and dependencies

### Decided by this addendum (for review)

- Layered model: Core-native node-local migration operation family plus
  CP-journaled cluster migration carrier/coordination; no second operation
  engine; reject bare CP-only and Core-only models for the reasons in §3.
- Ownership split in §3.3, additive boundaries in §3.4 (all marked proposed),
  and phase/progress mapping in §3.5.
- Safety invariants remain owned per §4; source intent/no-resume fencing must
  be durable in Core authority in core-managed mode; no agent-facing activation
  RPC; no silent legacy/ pause-first downgrade.
- Post-send cancellation/restart/reaper behavior: never rollback or resume
  source; `NeedsAttention`/blocked/inspect; forward completion only on safe
  evidence; orphan cleanup only for terminal/absent owners.
- Re-home is explicit, bounded, preflight-clean, per-VM, non-HA; no automatic
  evacuation on health failure; maintenance force records audit and does not
  hide active migrations.
- Network isolation remains unconditional with no toggle; WireGuard lab
  tunnel is lab-only and E09-qual still depends on E03 VLAN qualification.
- P7-3..P7-6 slicing, tests, high-risk disclosure, and evidence boundaries in
  §8.

### Open maintainer rulings / dependencies (not silently decided)

- **#1050 row 5/6 closure and all P7-10 rulings:** storage classes
  (rows 1/3/16), remaining row 8/9 effectors, broader row 4 restore cases,
  row 15 removal gate, #974, #1028, #1059, E14/#1112, E03/#865 VLAN, #186. This
  addendum does not close them or delete legacy code.
- **Additive contract/API details needing approval:** exact Core
  `OperationKind`/`MutationCommand` naming and whether source/destination are
  one role-discriminated kind or separate kinds; whether `CancelMigration` is
  a journaled operation kind or a separate Core control record given the
  one-effect-per-VM invariant; exact additive Core/CP migration filenames and
  fields; additive `CoreOperationKind` numbers and any proto fields for progress
  or capability negotiation; how Core/`chv-errors` preserves contract codes
  through the closed-alloy failure surface (without changing existing
  `RuntimeFailure` meanings or inventing contract codes). Explicit operator
  lifecycle recovery after post-send `NeedsAttention` is **not** an open
  override: it is limited to forward completion, deletion, backup/restore, or
  other actions preserving no-source-resume; any source-resume exception
  requires an ADR-033/contract change.
- **Runtime/qualification dependencies:** destination capacity and
  CPU-baseline preflight fields/checks (currently listed as `E09-qual` gaps),
  runtime capability negotiation and mixed-version support window, E03 VLAN
  isolation environment for E09-qual, destination `direct=true`/tap
  pre-creation/seed-model gaps, and blackout/scale measurement harness.
- **Re-home operator-surface details:** exact BFF/CLI/UI status and operator
  runbook wording, and audit-event presentation. P7-6 must record the chosen
  bounded behavior and tests before claiming row 6 progress; the trigger,
  stop-flag, and post-send scheduling decisions are recorded in §6.2.
- **Operator/human evidence:** no UI/CLI/operator usability or manual evidence
  is claimed; #1117/#1123/#1133 remain pending actual evidence.

## Related documents

- [`live-migration-cluster-spec.md`](live-migration-cluster-spec.md)
- [`chv-live-migration-v1`](../contracts/chv-live-migration-v1.md)
- [`ADR-033`](../adr/033-live-migration-shared-storage.md),
  [`ADR-016`](../adr/016-evolve-chv-agent-into-cellhv-core.md),
  [`ADR-029`](../adr/029-multi-host-dispatch.md)
- [`cellhv-core-operation-model.md`](../cellhv-core-operation-model.md),
  [`cellhv-core-journal-executor.md`](../cellhv-core-journal-executor.md)
- [`cluster-control-plane-spec.md`](cluster-control-plane-spec.md),
  [`chv-cluster-api-v1`](../contracts/chv-cluster-api-v1.md)
- [`legacy-authority-retirement.md`](../ops/legacy-authority-retirement.md),
  [`mode-feature-matrix.md`](../ops/mode-feature-matrix.md)
- [`Phase 7 plan`](../../plans/2026-12-20-phase-7-core-live-migration-and-lab-qualification.md),
  [`E09 epic`](../../plans/epics/cluster-1.0/E09-live-migration.md),
  [`E09 lab evidence`](../../evidence/cluster-1.0/E09-live-migration.md)
