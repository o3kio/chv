# P7-5 and P7-6 implementation handover

**Status:** investigation/handover (2026-12-22), landed and reconciled with
the current baseline by the [Day-2 Phase D plan](2026-12-24-day2-phase-d-migration-rehome-plan.md).
No product code, proto, schema, runtime behavior, branch implementation,
commit, or PR for P7-5/P7-6 was created by the original investigation session.
The blocking design questions in §4 are resolved in the Phase D plan §2.

**Original repository baseline:** `origin/main` at
`16edcdb46a83ceca8d5d24160b983c2b0d7ee723` (merge of PR #1189, P7-4
core-managed agent migration parity, commit `9e45725a`). **Current execution
baseline:** `origin/main` at `cd84777e` (O2c PR #1234 and outcome log PR #1235
merged); Core migrations end at `0017` and CP migrations end at `0107`, so
the next additive slots are Core `0018` / CP `0108`.

**Authority:** [Phase 7 completion plan](2026-12-21-phase-7-completion-and-first-lab-run.md)
and [core-managed live-migration design addendum](../specs/cluster/core-managed-live-migration-design.md)
(especially §§3.4–9), together with the
[live-migration contract](../specs/contracts/chv-live-migration-v1.md).
Those documents remain authoritative over this handover.

## 0. Guardrails and non-claims

These apply to both P7-5 and P7-6:

- #1050 remains **OPEN/NO-GO**. Do not close it, delete legacy code, collapse
  authority modes, or silently downgrade core-managed requests to legacy
  `local_precopy`/pause-first.
- Do not claim E09 qualification (3/5-node, 100-run, blackout SLO, scale),
  HA, automatic failover, self-healing, or automatic evacuation. No
  qualification/release claim may be inferred from hermetic tests.
- Do not mutate `v0.4.0-rc.23` tags/assets, `release/0.4`, host rc.23 services,
  or cut a stable tag. WireGuard remains lab-only configuration, not E03 VLAN
  qualification.
- Core migrations are immutable through `0017`; CP migrations are immutable
  through `0107`. Any new migration must be additive (`0018+` for Core,
  `0108+` for CP), must update
  `tests/fixtures/immutable-migrations.sha256`, and must not edit shipped
  files. Never hand-edit `gen/rust`; regenerate through the build when proto
  changes.
- Keep `chv-errors` structured errors, `tracing` logging, fail-closed
  capability/lane/authority handling, owner-scoped cleanup, and high-risk PR
  disclosure with linked verification evidence.
- Preserve explicit legacy behavior. Existing legacy tests and synchronous
  preflight refusal semantics must remain intact.
- Work happens on fresh isolated worktrees/branches from the current
  `origin/main` (P7-6 stacked on P7-5), with implementation/review subagents
  and full gates before PRs; do not merge unless explicitly requested.

## 1. Current working state at handover

- Main repo `/root/git/chv` was clean at `16edcdb4` before this handover.
- No P7-5 or P7-6 implementation branch, worktree, commits, or PRs exist.
- The existing P7-4 worktrees `/root/p7-4-parity`,
  `/root/p7-agent-parity`, and `/root/p7-core-substrate` are P7-4-era and
  should not be reused for P7-5.
- This handover is on the isolated doc-only branch
  `docs/p7-5-p7-6-handover` from `16edcdb4`.
- P7-5 design investigation found four blocking contract/observation/
  provisioning questions before implementation (section 4). They are **not**
  silently resolved; they need a bounded decision and tests before coding.
- P7-6 has not been investigated to implementation detail because it is
  stacked on P7-5 and depends on P7-5's Core lane and durable migration
  links.

## 2. What P7-4 already provides (merged baseline)

P7-4 is merged in `16edcdb4`. Useful facts for P7-5:

### Core model and store

- `crates/cellhv-core-types/src/lib.rs`
  - `OperationKind::{MigrateVm, CancelMigration}`.
  - `MutationCommand::MigrateVm` fields:
    `migration_id`, `vm_id`, `role`, `peer_node_id`, `mode`,
    `expected_placement_generation`, `handoff_epoch`, `receiver_url`.
  - `MutationCommand::CancelMigration` fields:
    `migration_id`, `vm_id`, `target_role`, `target_operation_id`,
    `expected_placement_generation`, `handoff_epoch`.
  - Migration commands are VM-subject, journal-only, `SharedStorageMemory`
    only, and validate positive generation/epoch/version, safe IDs, and
    `tcp://<IPv4>:<port>` receiver URLs.
  - Deterministic operation IDs:
    - role migration: `migration:{id}:{source|destination}`
    - cancel: `migration:{id}:cancel:{role}`
  - `MigrationPhase`, `MigrationRestartClass`, id helpers, and role parsing
    are in this crate.
- `crates/cellhv-core-store/migrations/0015_migration_operations.sql` and
  `0016_migration_cleanup_pending.sql` add the operation kinds and durable
  `migration_records` / `migration_cancellations` (the current head is
  `0017_network_attachment_operations.sql`; do not edit any pinned migration).
- `crates/cellhv-core-store/src/lib.rs`
  - `MigrationRecord` persists `migration_id`, `role`, `operation_id`,
    `vm_id`, `peer_node_id`, `mode`, `placement_generation`,
    `handoff_epoch`, `receiver_url`, `local_phase`, intent timestamps/reason,
    `send_invoked_at`, `receiver_ready_at`, `receive_started_at`,
    `receive_completed_at`, `cutover_observed_at`,
    `activation_observed_at`, `activated_at`, refusal fields, resolution
    fields, `terminal_at`, `active`.
  - Source records carry `intent_recorded_at` / `send_invoked_at`; destination
    records never carry source-only fields.
  - `accept_migration_operation` requires an **existing Core VM row**
    matching `expected_vm_version`; migration acceptance also enforces one
    active migration per VM, validates receiver URLs, deterministic op IDs,
    mode/pause-first, cancellation target identity, and fences.
  - `MigrationRecord` schema has a FK to `vms(vm_id)` (`ON DELETE RESTRICT`)
    and an active-unique index on `vm_id` where `active = 1`. Keep this in
    mind for any destination-definition provisioning or rollback design.
- `crates/cellhv-core-operations/src/lib.rs` and `authority_actor.rs`
  - Validation/acceptance, marker transitions, cancellation records.
  - `MigrationInspection` combines durable `MigrationRecord`, journal entry,
    pending cancellations, and the migration start fence. **This is a Core
    API type, not yet exposed over proto to the CP.**

### Core runtime

- `crates/chv-agent-runtime-ch/src/core_runtime.rs`
  - Destination `migrate_vm_destination`:
    - reads `authority.vm(vm_id)` and requires a pre-existing destination VM
      definition;
    - validates definition via `validate_migration_definition` (NFS raw,
      migratable, read-only refused, `direct=true`, same mount/path/fsid,
      etc.);
    - checks fresh `adapter.vm_info` conflict;
    - creates a standby VMM (serial off, no boot, standby volume opens with
      no write grant) only after ticket/validation paths;
    - persists standby/pre-send markers and `receiver_ready_at` after
      receiver readiness; once `receiver_ready_at` is durable, cancellation
      fails closed to `NeedsAttention`/no cleanup;
    - records receive started/completed, observes CP activation through
      `promote_standby_volume`, verifies running, records
      activation/activated.
  - Destination pre-send cleanup deletes adapter/runtime/volumes/standby, but
    currently does **not** delete a provisioned Core VM row (it assumed the
    destination VM row already existed).
  - Source `migrate_vm_source`:
    - requires a live running source VM via `adapter.get_vm_state`, validates
      definition/source disks;
    - commits `intent_recorded_at`, rechecks cancellation, commits
      `send_invoked_at`, then invokes send;
    - post-send/cutover proof semantics; never auto-resumes source.
  - Recovery/replay uses durable migration markers, not process memory or
    legacy NodeCache.

### Agent routing and proto

- `crates/chv-agent-core/src/agent_server.rs`
  - `migrate_vm_core`:
    - prevalidates with placeholder `tcp://192.0.2.1:49152`;
    - destination replays durable receiver URL or reserves a fresh endpoint,
      drops probe listener, adapts request, submits Core op, then waits in
      `core_destination_migration_ack` for durable `receiver_ready_at`;
    - source waits via `core_accept_ack_result_wait_for_terminal`;
    - missing durable readiness at success/timeout returns an error /
      `UNAVAILABLE`; CP must not dispatch source without destination proof.
  - `cancel_migration_core` journals deterministic cancel op; confirms target
    stop only pre-send; if target reached send or receiver-ready it returns
    gRPC `UNAVAILABLE` (queued, never falsely confirmed); terminal successful
    target returns `not_tracked`; only durable proof yields `cancelled`.
  - Legacy desired-state `ApplyVmDesiredState`/`CreateVm` generation-1 paths
    execute normal runtime creation (runtime dir, normal volume opens,
    NICs, VMM, boot if requested). They are **not** a safe definition-only
    destination standby provisioning path.
  - `ensure_status_vm` is a test fixture that bypasses executor effects and
    must not be promoted as a production provisioning path.
- `crates/chv-agent-core/src/legacy_core_adapter.rs`
  - Adapts Core `MigrateVm`/`CancelMigration` requests, validates IDs/fences,
    deterministic op IDs, role/receiver URL rules, idempotency metadata.
  - `convert_create_spec` is private; no safe destination VM-definition
    staging API exists yet.
- `proto/controlplane/control-plane-node.proto` current additive tags:
  - `MigrateVmRequest`: `migration_id=7`,
    `expected_placement_generation=8`, `handoff_epoch=9`,
    `expected_vm_version=10`, `role=11`.
  - `CancelMigrationRequest`: `vm_id=5`, `target_role=6`,
    `expected_placement_generation=7`, `handoff_epoch=8`,
    `expected_vm_version=9`.
  - `GetOperationStatusRequest`: `migration_id=5`, `role=6`.
  - `CoreOperationKind`: 1..13, with `MIGRATE_VM_SOURCE=11`,
    `MIGRATE_VM_DESTINATION=12`, `CANCEL_MIGRATION=13`; next free value is 14.
  - `MigrationConfig.mode=8`, `receiver_url=9`;
    `ResultMeta.receiver_url=6`; `MigrationPhase` shared values 9..14.
  - `GetOperationStatusResponse` currently returns journal
    `CoreOperationObservation` fields 1..9 only; it does **not** expose
    durable `MigrationRecord` markers, cancellations, or start fence.
  - `GetOperationStatus` handler supports migration kinds via derived IDs and
    identity binding, but only reports journal state/error/recovery
    assessment.

## 3. Current CP legacy path and extension seam

Relevant CP files and current facts:

- `crates/chv-controlplane-service/src/migration_shared.rs`
  - Legacy shared-storage state machine in
    `execute_shared_storage_migration` / `run_shared_state_machine`.
  - Helpers: `prepare_handoff_tickets`, `shared_preflight_for`,
    `preflight_shared_request`, `forward_recover_post_cutover`,
    `delete_pre_send_standby`, `release_stale_handoff_tickets`,
    `release_orphaned_handoff_tickets`, `rollback_before_send`,
    `resolve_failed_after_timeout`, `mark_needs_attention`,
    `resolve_endpoint`.
  - Legacy flow: preflight -> commit tickets -> destination standby via
    `build_destination_standby_spec` + `apply_vm_desired_state` +
    `wait_for_destination_vm` -> destination receiver URL ack validation ->
    Transferring -> CP `send_invoked_at` -> source legacy dispatch -> cutover
    -> guarded Cutover/Activating -> activate tickets at E+1 -> wait
    destination promotion -> atomic placement + Completed.
  - Pre-send failures rollback/release tickets; post-send failures enter
    `NeedsAttention` with no rollback/source resume.
  - `prepare_handoff_batch` commits all tickets in one transaction, but
    `PreparedTicket` is per-volume and each lease has its own
    `handoff_epoch`; Core migration protocol currently has one
    `handoff_epoch` per role record/request.
- `crates/chv-controlplane-service/src/migration.rs`
  - Migration schema phases/phases mapping, `create_migration_record`,
    restart recovery, `migration_retry_disposition`, guarded
    `complete_migration_atomically`, `request_migration_cancel_with_audit`
    (currently queues `agent_cancel_pending` only for `Failed`/`RolledBack`).
  - Restart recovery: shared `Cutover`/`Activating` forward-recover through
    `forward_recover_post_cutover`; shared post-send maps to
    `NeedsAttention`; pre-send shared rows map to `RolledBack`.
- `crates/chv-controlplane-service/src/migration_reaper.rs`
  - Stall detection, pending agent cancels, blocked resume, orphan cleanup.
  - Currently calls legacy `CancelMigration` without Core role/fence fields,
    releases owner-scoped prepared tickets, and resumes only legacy
    non-shared rows. Must never queue legacy source resume for shared/Core
    rows; Core cancellation/cleanup must be safe and owner-scoped.
- `crates/chv-controlplane-service/src/orchestrator.rs`
  - `MigrateVm` dispatcher creates migration row and selects shared or legacy
    execution path.
  - `CoreOperationObservation` / `observe_core_operation_status` currently
    covers snapshot/volume/restore/resize kinds, not migrations.
  - `NodeClient::migrate_vm`/`cancel_migration` currently build legacy
    requests; CP must populate Core identity/fence fields for Core rows.
  - `build_destination_standby_spec` is the legacy standby provisioning path
    and must not be used as a silent Core fallback.
- `crates/chv-controlplane-service/src/lifecycle.rs`
  - Direct `migrate_vm` admission/preflight/replay; synchronous preflight
    refusal journals nothing.
  - Core-managed `drain_node` currently refuses with `DRAIN_BLOCKED` unless
    `allow_workload_stop` (which journals `StopVm`), or is stop-based; no
    migration/re-home plan exists.
  - `enter_maintenance` force only records reason/state; no migration/re-home.
- `crates/chv-controlplane-store` and
  `cmd/chv-controlplane/migrations/`
  - The historical handover baseline ended at `0103_volume_migrations.sql`
    (current head is `0107_node_feature_capabilities.sql`; next additive slot
    is `0108+`). CP `migrations` schema originates at `0038`, with shared fields
    in `0085`/`0086`/`0087` and cancel/reaper fields elsewhere.
  - `MigrationRecord` selects do not yet include Core operation links, lane,
    authority, or durable Core markers.

## 4. Blocking design decisions before P7-5 coding

Do not implement an unsafe shortcut for these. Recommended direction is to
take the smallest additive, fail-closed contract that preserves the
normative ordering.

### 4.1 Expected Core VM version / state observation

**Problem.** Core-managed `MigrateVmRequest` requires a positive
`expected_vm_version` (and it is part of Core acceptance/CAS/idempotency).
CP currently has no read-only way to observe the source/destination Core VM
resource version/state through the agent proto. Re-reading live version on
replay is wrong because a prior accepted operation advances the version and
would turn an idempotent replay into an idempotency/version conflict.

**Recommendation.** Add a minimal read-only agent observation surface (for
example a LifecycleService/observer RPC returning VM existence, Core
resource version, observed state/freshness, and identity binding; or an
equivalent additive response contract) that CP calls during read-only
preflight. Persist the selected `expected_vm_version` plus migration
placement generation, handoff epoch, and role Core operation identities
durably on the CP migration row so dispatch/replay/restart reuse the exact
fence rather than doing a fresh live-version read. Every retry/recheck must
fail closed on stale/unknown/mismatched observation and never fabricate a
default version. Keep P7-4's zero/missing-field refusal semantics intact.

### 4.2 Destination Core VM definition provisioning

**Problem.** Core destination migration requires an existing destination VM
row/definition before acceptance (`accept_migration_operation`) and runtime
execution (`authority.vm(vm_id)`), but no production-safe definition-only
provisioning path exists:
- `CreateVm` / `ApplyVmDesiredState` generation-1 creates/executes a normal
  runtime VM and would conflict with the destination standby conflict check;
- `ensure_status_vm` is test-only and bypasses executor effects;
- CP legacy `build_destination_standby_spec` + `apply_vm_desired_state` is
  the legacy lane, not a Core path.

**Recommendation.** Add a narrowly scoped additive Core contract for
destination migration definition staging (either an additive field on the
destination migration request/acceptance or a dedicated journal-only
definition-staging command), owned by Core and bound to the destination
migration operation. It must:
- validate the CP-provided `VmDefinition` with the same migration rules
  (NFS raw, migratable, no read-only, O_DIRECT, identical export/path/fsid,
  safe IDs, etc.) before acceptance/journaling;
- create/stage the destination definition without creating a VMM, booting,
  attaching NICs, opening normal writable volumes, or taking a write grant;
- preserve one-active-per-VM and destination conflict checks;
- make the staged definition available to the destination runtime for
  standby creation, while keeping the active `vms` row lifecycle/FK
  constraints in mind (`migration_records` and `operations` reference
  `vms` with `ON DELETE RESTRICT`);
- provide safe pre-send rollback/cleanup of the staged definition, and never
  clean up or downgrade after durable `receiver_ready_at`/post-send; cleanup
  finalization failures park `NeedsAttention`/`cleanup_pending`;
- keep unknown/unsupported lane or contract fields fail-closed on downgrade.

Do not implement a hidden call to legacy desired-state/CreateVm as the
destination provisioning step.

### 4.3 Uniform vs per-volume handoff epochs

**Problem.** CP commits `handoff_prepared(E+1)` per volume in one batch and
currently stores a per-volume epoch, while Core `MigrationRecord` and
`MigrateVmRequest` carry a single `handoff_epoch`. Mixed per-volume epochs
would make the Core fence/activation identity ambiguous.

**Recommendation.** Start with uniform epoch enforcement: preflight/ticket
preparation requires every attached volume's prepared `E+1` epoch to be the
same; if not, fail closed with a typed refusal and release prepared tickets
before any destination/source dispatch. Ensure synchronous refusal journals
nothing when observable read-only. Only add per-volume epoch fields to
proto/Core/CP if evidence proves mixed epochs are valid and required; that
would be a larger additive contract change and must be covered by tests for
fencing/activation/rollback.

### 4.4 Durable migration marker observation

**Problem.** CP restart/recovery, cancel/receiver-ready handling, reaper,
stall detection, orphan cleanup, and forward completion need authoritative
node-local durable markers (`local_phase`, `intent_recorded_at`,
`send_invoked_at`, `receiver_ready_at`, `receive_started_at/completed_at`,
`cutover_observed_at`, `activation_observed_at`, `activated_at`, refusal/
resolution, active/terminal, start fence, pending cancellations). The
current `GetOperationStatus` response exposes only journal state/error/
recovery assessment.

**Recommendation.** Add a validated read-only migration observation surface
(extend `GetOperationStatusResponse` additively with durable migration
markers/cancellations/start fence, or add a dedicated read-only RPC) that:
- derives/binds identity from the request (`migration_id`, role, kind,
  subject/generation) and rejects identity mismatch;
- returns no secrets and is strictly read-only (no completion/cleanup/state
  mutation);
- distinguishes not-found / unsupported / legacy observation from a real
  unavailable error, with CP fail-closed treatment for every unknown or
  mismatched observation;
- feeds CP's `CoreOperationObservation` recovery/cancel/reaper paths with
  exact durable proof.

CP must not infer receiver-ready/post-send proof from a transport timeout or
an ambiguous agent error. Core source/destination operation outcomes must
map to the normative phase table: destination dispatch only after CP
`handoff_prepared(E+1)`, source dispatch only after CP `send_invoked_at`,
`Cutover` only on proven send/destination completion, activation before
atomic placement + `Completed`, and any post-send ambiguity to
`NeedsAttention`/blocked with no rollback/resume/retry.

## 5. P7-5 execution checklist

**Branch/worktree:** `feat/p7-5-cp-core-migration-orchestration` from
`origin/main` at/after `16edcdb4`; implement in an isolated worktree with a
bounded subagent that does not push.

### Scope/files

- `crates/chv-controlplane-service/src/migration_shared.rs`: add explicit
  Core-managed orchestration branch; preserve legacy branch unchanged.
- `migration.rs`, `migration_reaper.rs`, `orchestrator.rs`: lane/authority
  selection, Core dispatch/observation, durable links/markers, preflight/
  ticket/standby/receiver/send/cutover/activation/placement ordering,
  cancel/recovery/reaper/orphan cleanup, placement conflict/stale-generation
  fencing.
- `crates/chv-controlplane-service/src/node_client.rs` (and related client
  types): populate additive Core migration/cancel identity+fence fields and
  observe migration markers/status.
- `crates/chv-controlplane-store` + one additive CP migration `0108+` only
  if required: Core source/destination operation IDs/links, lane/authority
  fence, durable selected expected VM version/handoff epoch, any needed
  recovery markers. Unknown lane/mode must fail closed on downgrade.
- Additive Core/proto changes only as required by section 4 (likely Core
  `0018+`, additive proto tags/response fields, agent/runtime/store/ops
  wiring, proto regeneration). Never edit `gen/rust`.
- Reuse existing migration routes/request types and BFF/CLI/status surfaces;
  add only approved additive status/refusal fields where needed; invent no
  new public migrate route.

### Required behavior and tests

- Both legacy and core-managed authority lanes where behavior differs;
  explicit legacy regression; no silent legacy lane entry; unknown/
  capability-mismatch refusal.
- Synchronous preflight refusal journals nothing; idempotent replay;
  accepted-without-dispatch truth gap closed (no accepted row without
  durable attempt/truthful failure path).
- CP restart at `Prepared`, `Transferring`, post-send, `Activating`, and
  placement commit; re-derive safely and never resend/rollback/resume
  illegally.
- Destination failure pre-cutover; source send failure/unknown; cancel
  before/after send; durable receiver-ready boundary; post-send ambiguity ->
  `NeedsAttention`/blocked with no rollback/resume/retry.
- Reaper stall/blocked resume, owner-scoped orphaned ticket/standby cleanup,
  no legacy resume for shared/Core rows; placement conflict/stale generation
  fencing; Core row owner/identity validation.
- Core operation cancellation semantics (pre-send confirm, post-send/
  receiver-ready queued as `UNAVAILABLE`/`NeedsAttention`, never falsely
  confirmed).
- Existing legacy migration tests remain green.

### Validation

Targeted `cargo check/test/clippy` for affected packages first, then full
repository gates:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo build --workspace
python3 -B -m unittest tests/test_migrations_immutable.py
make docs-check
git diff --check
```

Run proto lint/breaking checks when proto changes and full UI gates only if
`ui/` is touched. Commit signed with the repository's configured signing key;
PR must include truthful summary, scope, tests, linked issues, explicit
non-claims, and high-risk disclosure.

## 6. P7-6 handover

**Not started.** Stack branch `feat/p7-6-cp-core-drain-rehome` on the
reviewed P7-5 branch/head (PR against P7-5 until P7-5 is merged; final
rebasing/targeting follows repository policy).

The design addendum §6.2 and Phase 7 plan §2.3 are authoritative. Key
requirements to carry forward:

- Only explicit operator `DrainNode` on a core-managed node starts a re-home
  plan. No automatic evacuation on node health failure, heartbeat loss,
  partition, `Degraded`, scheduling pause, or maintenance entry; no HA/
  failover/self-healing claim.
- Durable, level-triggered/resumable plan with per-VM state and truthful
  audit/status through existing surfaces; use existing canonical metrics/
  audit only.
- Per-VM read-only preflight and typed refusal: VM stays running; checks
  include shared raw/O_DIRECT, shared memory, same export/path, bridged/
  access-VLAN networking, unconditional migration-network isolation, CPU
  baseline/capacity, destination `TenantReady`/health/freshness/headroom,
  anti-affinity, destination conflict, active migration/volume conflicts,
  local seed/unsupported devices. Missing capacity/CPU-baseline checks fail
  closed, not guessed.
- Explicit operator target handling and placement refusal codes; no silent
  weaker placement.
- Partial failure rules: completed stays completed at destination; pre-send
  failed/cancelled stays source (`RolledBack`); post-send failure/unknown is
  `NeedsAttention` and blocks node-empty goal. Once any VM on the node enters
  post-send `NeedsAttention`, stop scheduling new VMs on that node until
  explicit operator action after inspection; preserve no-source-resume.
- `allow_workload_stop` keeps explicit stop semantics for non-evacuated VMs;
  never silently converts stop to migration or migration to stop. No
  auto-stop/rollback of post-send `NeedsAttention`.
- `EnterMaintenance` with running/preflight-blocked workloads refuses
  `DRAIN_BLOCKED` unless `force=true` + non-empty reason; force records
  audited reason, performs no migration/stop, and must not hide/cancel a
  non-terminal migration/re-home plan (refuse force while active or
  explicitly record/alert remaining workload, no silent cleanup).
- Blocked drain never auto-cancels to `Cordoned`. Explicit operator cancel
  stops scheduling further evacuations: pre-send attempts cancel safely;
  post-send attempts remain `NeedsAttention`.
- CP restart/reaper convergence; no auto-evacuation; per-VM truthful status/
  audit; tests listed in plan §2.3 and addendum §6.2.

Additive CP plan/entry tables (if required) must use the next CP migration
number after P7-5's head and update immutability pins.

## 7. Suggested next move

1. Decide and record sections 4.1–4.4 (prefer minimal safe additive contracts
   and fail-closed behavior) and check whether the design/contract docs need
   companion updates before implementation.
2. Create a fresh isolated P7-5 worktree/branch from `16edcdb4` (or then-
   current `origin/main` including P7-4):
   `feat/p7-5-cp-core-migration-orchestration`.
3. Give one bounded implementation subagent the finalized P7-5 scope,
   including additive Core/CP/proto contracts, migrations, and test matrix.
4. Inspect the diff, run targeted crate checks/tests/clippy, proto
   regeneration/lint, migration immutability checks, then dispatch an
   independent review subagent. Fix findings and rerun until `NO FINDINGS`.
5. Run full repository gates, commit signed, push, and open the P7-5 PR
   without merging.
6. Create stacked P7-6 worktree/branch from the reviewed P7-5 head; repeat
   implementation, review-to-`NO FINDINGS`, fixes, full gates, and open PR.

## 8. Key files quick reference

| Area | Files |
|---|---|
| Design/contract authority | `docs/specs/cluster/core-managed-live-migration-design.md`, `docs/specs/contracts/chv-live-migration-v1.md`, `docs/plans/2026-12-21-phase-7-completion-and-first-lab-run.md` |
| Proto | `proto/controlplane/control-plane-node.proto` (never hand-edit `gen/rust`) |
| Core types/ops/store | `crates/cellhv-core-types/src/lib.rs`, `crates/cellhv-core-operations/src/lib.rs`, `crates/cellhv-core-operations/src/authority_actor.rs`, `crates/cellhv-core-store/src/lib.rs`, `crates/cellhv-core-store/migrations/` |
| Agent Core lane | `crates/chv-agent-core/src/agent_server.rs`, `crates/chv-agent-core/src/legacy_core_adapter.rs`, `crates/chv-agent-core/src/migration.rs` |
| Core runtime | `crates/chv-agent-runtime-ch/src/core_runtime.rs` |
| CP migration orchestration | `crates/chv-controlplane-service/src/migration_shared.rs`, `migration.rs`, `migration_reaper.rs`, `orchestrator.rs`, `node_client.rs`, `lifecycle.rs` |
| CP store/schema | `crates/chv-controlplane-store/`, `cmd/chv-controlplane/migrations/` |
| Migration immutability | `tests/test_migrations_immutable.py`, `tests/fixtures/immutable-migrations.sha256` |
| Non-claims/retirement | `docs/specs/ops/legacy-authority-retirement.md`, #1050/#871 |

**Do not proceed from this handover by silently treating proposed proto/
schema/Core contracts as already approved or implemented.** Validate the
exact current code and design rulings first, then implement with tests and
truthful PR evidence.
