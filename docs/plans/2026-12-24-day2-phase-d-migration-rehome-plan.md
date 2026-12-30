# Day-2 Phase D execution plan: O3 lab qualification, P7-5 CP migration orchestration, and P7-6 drain/re-home

**Status:** execution plan (2026-12-24), recorded before implementation.

**Baseline:** `origin/main` at `cd84777e` (PR #1234 O2c and PR #1235
outcome log merged; ADR-053 O2a/O2b/O2c implemented behind default-off,
unadvertised capability gates; P7-3 and P7-4 merged; Core migrations end at
`0017_network_attachment_operations.sql`; CP migrations end at
`0107_node_feature_capabilities.sql`).

**Predecessor plans:**
[`2026-12-24-day2-phase-o2b-o2c-execution-plan.md`](2026-12-24-day2-phase-o2b-o2c-execution-plan.md),
[`2026-12-21-phase-7-completion-and-first-lab-run.md`](2026-12-21-phase-7-completion-and-first-lab-run.md),
and the P7-5/P7-6 handover
[`2026-12-22-p7-5-p7-6-implementation-handover.md`](2026-12-22-p7-5-p7-6-implementation-handover.md)
(landed/reconciled onto this plan's baseline).

**Design authority:**
[`core-managed-live-migration-design.md`](../specs/cluster/core-managed-live-migration-design.md),
[`live-migration-cluster-spec.md`](../specs/cluster/live-migration-cluster-spec.md),
[`chv-live-migration-v1`](../specs/contracts/chv-live-migration-v1.md), and
ADR-016/029/030/033/050. Those documents remain authoritative; this plan
records the bounded execution order, the P7-5 handover design rulings, review
loops, and PR gates.

This is an execution plan. It changes no product/runtime code, release branch,
tag, asset, qualification claim, or legacy disposition by itself.

## 1. Scope, invariants and non-claims

This batch closes the remaining Phase 7 implementation slices and records the
bounded O3 qualification plan for the merged ADR-053 online operations:

| Track | Work package | Issue | Branch / worktree | Mode |
|---|---|---|---|---|
| T0 | Record the plan and P7-5 handover design rulings | — | `docs/next-phase-day2-phase-d-plan` / `/root/chv-phase-d-plan` | Docs-only |
| T1 | P7-5 CP core-managed shared-storage migration orchestration | #871, #1050 row 5 | `feat/p7-5-cp-core-migration-orchestration` / `/root/chv-p7-5` | Fresh worktree from `origin/main` |
| T2 | P7-6 CP-driven core-managed drain/re-home | #1050 row 6, #871 | `feat/p7-6-cp-core-drain-rehome` | Stacked on T1 |
| T3 | ADR-053 O3 bounded nested-KVM lab qualification | #480, #1050 rows 8/9/16 context | deferred or parallel lab-only | Only after T1/T2 merges or on separate exact artifacts; tokens stay unadvertised |
| T4 | ADR-053 O4 token enablement, UI/CLI, docs | ADR-053 §7 | deferred | Only after O3 evidence |
| T5 | B4 live CPU/memory implementation (#1204) | #1204 | deferred | Requires its own bounded plan from ADR-052 |
| T6 | rc.23 Stage C operations | release status | observation only | No release mutation |

Hard invariants for every WP:

- Do not commit to `main`. One branch/worktree per WP; T2 is stacked on T1
  only because both modify shared CP migration/lifecycle files. Open T2 as a
  stacked PR with its base set to the T1 branch and disclose the stack;
  retarget T2 to `main` after T1 merges and re-run required checks.
- Commit messages and PR bodies use `Refs #N` only. Never put a closing keyword
  before an issue reference; grep before every commit/push/PR.
- Preserve release invariants: do not modify `release/0.4`, tags, assets, or
  host rc.23 services/configs/data; do not tag stable `v0.4.0`; Stage C stays
  open and time-gated.
- Keep #1050 OPEN/NO-GO. No legacy authority deletion, no authority-mode
  collapse, no second authority path, and no capability overclaim.
- Explicit legacy behavior remains unchanged. Core-managed requests never
  silently fall back to legacy `local_precopy`/pause-first, legacy desired-state
  provisioning, or legacy replay.
- New SQL migrations are additive, never edit a pinned migration, register Core
  migrations in `crates/cellhv-core-store/src/lib.rs`, and pin every new
  migration in `tests/fixtures/immutable-migrations.sha256`.
- Never hand-edit `gen/rust`. If `/proto` changes, regenerate via workspace
  `cargo build` and commit only the refreshed generated output as part of the
  normal build workflow.
- ADR-053 online tokens stay default `false` and unadvertised; O2c remains
  default-off/unqualified; no UI/CLI online control is added.
- #1050 rows 5/6 are updated only with truthful implementation scope and linked
  test evidence. No E09 qualification, 3/5-node, 100-run, blackout SLO,
  split-VM scale, HA, auto-failover, or self-healing claim is made.
- High-risk disclosure and linked verification evidence are required in every
  implementation PR per `CONTRIBUTING.md`.

### Migration slot reservation

At plan baseline `main` was at Core migration
`0017_network_attachment_operations.sql` and CP migration
`0107_node_feature_capabilities.sql`; the table below records the actual slot
outcomes as they landed. Current Wave 9 baseline (2026-12-29, `a34553a4`) is
Core `0020`, CP `0116`, monitoring `0002`, and nwd-core `0003`; see the
[Wave 9 plan](2026-12-29-wave9-open-issue-analysis-and-next-phase-plan.md) §5.

| Branch | Core migration | CP migration |
|---|---|---|
| P7-5 | **Actual outcome (2026-12-25):** `0018_migration_destination_staging.sql` for staging ownership/cleanup state, pinned in `tests/fixtures/immutable-migrations.sha256`; never edited `0017`. No extra Core migrations. | **Actual outcome (2026-12-25):** `0108_core_managed_migration_orchestration.sql` for CP lane/fences/observation/cancel links, pinned in `tests/fixtures/immutable-migrations.sha256`; never edited `0107`. No extra CP migrations. |
| P7-6 | **Actual outcome (2026-12-25):** none — no Core `0019`; reuses existing Core migration records/operations. | **Actual outcome (2026-12-25):** `0109_node_rehome_plans.sql` for durable re-home plan/entries, pinned in `tests/fixtures/immutable-migrations.sha256`; never edited `0108`. No extra CP migrations. |
| #1213 L7 (Wave 8) | **Actual outcome (2026-12-28, merged via PR #1325):** `0020_iso_media_boot_order_operations.sql` for the stopped-VM ISO media/boot-order operation-kind CHECK expansion and `attachments.kind='media'` indexes, pinned in `tests/fixtures/immutable-migrations.sha256`; no historical migration edited. | **Actual outcome (2026-12-28, merged via PR #1325):** `0116_vm_iso_media_boot_order.sql` for additive media desired state and boot-order carrier, pinned in `tests/fixtures/immutable-migrations.sha256`; no historical migration edited. |
| #1208 L8 (Wave 8) | **Actual outcome (merged via PR #1322):** none — no Core migration. | **Actual outcome (merged via PR #1322):** none — no CP migration. |
| Wave 9 L4b/L7/L8/L9 | no slots reserved at 2026-12-29 baseline; see [Wave 9 plan](2026-12-29-wave9-open-issue-analysis-and-next-phase-plan.md) §5. Next free Core slot `0021`. | no slots reserved at 2026-12-29 baseline; next free CP slot `0117` (`#974` expects one additive CP migration after ruling; L4b only if design proves necessary). |
| #974 L9 (Wave 10) | **Actual outcome (2026-12-29):** none — no Core migration; reuses existing volume/operation rows. | **Actual outcome (2026-12-29):** `0118_volume_create_operation_identity.sql` for the nullable immutable `volume_desired_state.create_operation_id` marker and its immutability trigger, pinned in `tests/fixtures/immutable-migrations.sha256`; CP `0117` is owned by in-flight `#1350`, no historical migration edited. |
| #1256 slice 3b (Wave 10 L11) | **Actual outcome (2026-12-29):** none — no Core migration; durable Core CPU allocation remains on the future JSON carrier. | **Actual outcome (2026-12-29):** `0119_vm_cpu_allocation_carrier.sql` for additive `vm_cpu_placement`, `node_cpu_inventory`, and `node_cpu_topology` carrier/inventory tables, pinned as `ab43a0cac7b69f0a93089295d9e957ae163bc080c062e18b08f061d4c6a6b886` in `tests/fixtures/immutable-migrations.sha256`; no historical migration edited. CP `0117`/`0118` remain unclaimed by this lane. |
| O3/O4 | none | none |

If implementation evidence requires a migration beyond this table, stop and
update this plan before adding it. Update this table with the actual outcome
before opening each PR. P7-5 used exactly the two reserved additive migrations
above and added no others.

## 2. P7-5 design rulings (handover §4.1-4.4)

These rulings are resolved from the verified `cd84777e` code baseline. They
choose the smallest additive, fail-closed contract; anything larger stops and
updates this plan first.

### 2.1 Expected Core VM version / state observation (§4.1)

- Add one read-only agent RPC `ObserveVmCoreState` on the node lifecycle
  service. It is bound to the authenticated node identity and returns
  `FOUND`/`ABSENT`/`CLEAN_STAGING_TOMBSTONE`/`OBSERVATION_UNSUPPORTED`/
  `IDENTITY_MISMATCH`, a positive Core resource version, requested/observed
  power state, and a server-generated observation timestamp. It is strictly
  read-only, mutates no journal/VM/runtime/lease state, and returns no
  definition JSON or secrets.
- CP calls it during synchronous read-only preflight only: source must be
  `FOUND`, Running/fresh/placed on the source; destination must be `ABSENT`
  or a provenance-bound `CLEAN_STAGING_TOMBSTONE` owned by this VM (a live
  or normal tombstoned destination refuses `MIGRATION_DEST_CONFLICT`).
  Zero/missing version, stale/unknown observation, wrong node/VM identity,
  unsupported agent, or transport unavailability all refuse before
  journaling/tickets/dispatch.
- Persist the selected source/destination `expected_vm_version`, CP placement
  generation, uniform handoff epoch, lane, and deterministic Core role
  operation identities durably on the CP migration row (`0108`). Replay,
  retry, and restart reuse only those persisted fences and never re-read live
  versions or fabricate defaults; a mismatched request is refused. Existing
  P7-4 zero/missing-field refusal semantics remain unchanged.

### 2.2 Destination Core VM definition provisioning (§4.2)

- Add additive `MigrateVmRequest.destination_vm_definition_json = 12`, valid
  only for Core `role=DESTINATION` shared-storage memory mode. Core validates
  the canonical `VmDefinition` with one shared migration validator extracted
  from `core_runtime.rs::validate_migration_definition` and used by both
  acceptance and runtime. Reject qcow2/local/non-migratable/read-only/
  non-O_DIRECT/export-path-fsid mismatch/unsupported network/unsafe IDs/wrong
  role or mode, and reject the field on source/legacy requests.
- Core acceptance atomically validates and stages the definition with staging
  provenance plus accepts the destination migration operation at the matching
  positive `expected_vm_version`. Staging creates no VMM, boot, NIC, writable
  volume, or write grant; the destination runtime reads the staged definition
  only for serial-off, standby, no-write/no-boot behavior.
- Add Core `0018_migration_destination_staging.sql` for durable staging
  ownership/cleanup state. Because `operations.vm_id` and
  `migration_records.vm_id` are `ON DELETE RESTRICT`, pre-send cleanup uses a
  controlled tombstone of a staging-owned definition, never physical deletion
  and never tombstoning an unrelated VM. Cleanup is allowed only pre-send and
  before durable `receiver_ready_at`; cleanup failure parks
  `cleanup_pending`/`NeedsAttention`. After `receiver_ready_at`/send there is
  no cleanup, rollback, or source resume. Legacy `CreateVm`/
  `ApplyVmDesiredState`/`build_destination_standby_spec` are never called as
  hidden Core provisioning.
- A dedicated journal-only staging command (reserving `CoreOperationKind` 14)
  is rejected for this slice because it adds a second operation/crash window.

### 2.3 Uniform vs per-volume handoff epochs (§4.3)

- Enforce one uniform prepared `E+1` across all attached volumes in v1.
  `VolumeLeaseRepository::prepare_handoff_batch` verifies every volume has the
  same positive prepared epoch inside the existing transaction and rolls back
  all tickets on mixed/missing epochs with the existing typed
  `MIGRATION_LEASE_CONFLICT` refusal. `prepare_handoff_tickets` keeps a
  defensive post-commit equality check and owner-scoped release before any
  dispatch.
- Read-only preflight verifies current source claims can produce one uniform
  `E+1` before journaling; mismatch/unknown refuses synchronously with no
  lease mutation. Persist the single `core_handoff_epoch` on the CP migration
  row and use that exact value for destination/source/cancel/activation.
  Replays compare persisted epoch; no per-volume proto/Core fields are added
  in this slice.

### 2.4 Durable migration marker observation (§4.4)

- Extend `GetOperationStatusResponse` additively with field `4`
  `MigrationObservation` instead of adding a second observation RPC. Reuse
  existing request identity fields (`migration_id = 5`, `role = 6`) and the
  existing `MigrationInspection`/`MigrationRecord`/`MigrationCancellation`/
  `MigrationStartFence` view: local phase, active/terminal, intent/send/
  receiver-ready/receive/cutover/activation timestamps, refusal/resolution,
  unresolved source intent, start fence, and pending cancellations.
- Identity is derived and bound from `(kind, subject_id, generation,
  migration_id, role)`; any mismatch returns `IDENTITY_MISMATCH`. Distinguish
  `AVAILABLE`, `NOT_FOUND`, `LEGACY_UNSUPPORTED`, `IDENTITY_MISMATCH`, and
  transport/unsupported observation. It is strictly read-only, mutates no
  Core/agent state, and returns no secrets or definition payloads.
- CP consumes it through `node_client.get_operation_status` and migration-aware
  `CoreOperationObservation` mappings. Timeouts/ambiguous errors are never
  proof of receiver-ready/cutover/activation. CP dispatches destination only
  after prepared tickets, source only after durable `send_invoked_at`, enters
  `Cutover` only on durable send/destination proof, activates only behind the
  guarded `Cutover -> Activating` transition, and completes only after
  observed destination activation/promotion plus atomic placement CAS. Any
  post-send ambiguity becomes `NeedsAttention` with no rollback/resume/retry.

### 2.5 CP lane isolation and recovery rules

- Add durable `migration_lane` (`legacy` default, `core` explicit, unknown
  refused) plus Core fence/operation/observation columns in CP
  `0108_core_managed_migration_orchestration.sql`. Core rows require all Core
  fence fields; legacy rows remain unchanged. The lane is written at creation
  and is immutable across retry/restart; a Core-capable request that cannot
  satisfy Core prerequisites refuses rather than silently entering legacy.
- Keep the existing legacy shared state machine unchanged for explicit legacy
  rows. Add an explicit Core branch with the ordering in §2.1-§2.4. Restart
  recovery, cancel, reaper, and orphan cleanup branch on persisted lane and
  Core durable proof first; never call legacy `resume_source_vm` or
  phase/timeout-only rollback for shared/Core rows. Cancel is confirmed only
  from durable observation (pre-send) or remains pending/blocked/`NeedsAttention`
  after send/receiver-ready; no gRPC ack alone confirms cancellation.
- Owner-scoped cleanup releases prepared tickets and cleans staging only after
  durable pre-send proof; failures park `cleanup_pending`/`NeedsAttention`.
  Placement conflict/stale generation refuse. No accepted-without-dispatch
  truth gap: every accepted Core row has durable dispatch/failure evidence.

### 2.6 P7-6 re-home design ruling

- Implement P7-6 as the design addendum §6 explicit bounded plan: CP
  `0109_node_rehome_plans.sql` adds `node_rehome_plans` and
  `node_rehome_plan_entries` (plan states `Active`/`Blocked`/`NeedsAttention`/
  `Completed`/`Cancelled`; per-VM states
  `Pending`/`Preflighting`/`Migrating`/`Completed`/`Blocked`/`Failed`/
  `RolledBack`/`NeedsAttention`/`Cancelled`), one in-flight re-home migration
  per plan, explicit optional `target_node_id`, and no automatic evacuation.
- Core-managed `drain_node` creates/reuses the durable plan and sets drain
  intent; legacy drain behavior is unchanged. Only eligible VMs migrate via
  the P7-5 Core shared-migration entry point; explicit non-migratable refusals
  stay running and become `Blocked`. `allow_workload_stop` remains explicit
  `StopVm` only and never converts to migration or stops post-send
  `NeedsAttention` VMs.
- Add strict re-home preflight (invoked before journaling and revalidated
  before tickets/send) covering destination capacity `MIGRATION_DEST_CAPACITY`
  from fresh placement/VM resources, authoritative CPU baseline compatibility
  `MIGRATION_CPU_INCOMPATIBLE` (absent/stale/incompatible refuses; never
  inferred from empty capabilities), full source/destination health/freshness/
  schedulability/membership/paused gates, destination conflict, and existing
  shared migration checks. Explicit target never falls back; automatic
  placement uses existing placement semantics.
- `Completed` requires fresh proof that no may-run workload remains; the node
  remains `Draining` and never auto-enters `Maintenance`. `NeedsAttention`
  blocks further scheduling and requires explicit operator inspection/resume;
  no retry/rollback/stop of the ambiguous VM. Cancel never auto-converts to
  `Cordoned`/`Maintenance`. `enter_maintenance(force=true)` still requires a
  non-empty reason, never migrates/stops, never hides/cancels plans, and is
  refused while an active/unresolved plan or migration exists unless the
  operator explicitly cancels/resolves it first. Audit/status surface stays
  truthful and minimal; no HA/auto-failover claim.

## 3. Track T1: P7-5 CP core-managed shared-storage migration orchestration

**Goal:** on core-managed nodes, CP orchestrates the merged Core/agent
migration operation family end to end for shared-storage memory-only live
migration, preserving the legacy authority lane unchanged.

**Scope:** to be finalized with §2. Includes `migration_shared.rs`,
`migration.rs`, `migration_reaper.rs`, `orchestrator.rs`, `node_client.rs`,
CP store/schema, additive proto/Core/agent observation and destination
definition staging per §2, tests, and retirement row 5 update. No public
migrate route is invented.

**Required tests:** both legacy and core-managed authority where behavior
differs; synchronous preflight refusal journals nothing; idempotent replay;
CP restart at `Prepared`/`Transferring`/post-send/`Activating`/placement
commit; destination failure pre-cutover; source send failure/unknown; cancel
before/after send and after receiver-ready; reaper stall/blocked resume;
owner-scoped orphan cleanup; placement conflict/stale generation; no
accepted-without-dispatch truth gap; no silent legacy lane entry; existing
legacy tests remain green; additive migration/proto regeneration checks.

## 4. Track T2: P7-6 CP-driven core-managed drain and re-homing

**Goal:** implement explicit, bounded, CP-driven re-home plans per design
addendum §6.2 and handover §6; no automatic evacuation on health failure.

**Scope:** `lifecycle.rs` (`drain_node`/`enter_maintenance` core-managed
semantics), bounded re-home service/module, additive CP plan/entry schema,
reuse of shared migration preflight/entry points, truthful operator status via
existing surfaces (BFF/CLI/UI only if required), audit/observability, and
retirement row 6 update.

**Required tests:** to be finalized from §2/§4 design; includes no-workload
drain, migratable plan, per-VM preflight refusal leaves VM running, capacity/
health fail-closed, successful evacuation, partial failure with post-send
`NeedsAttention` blocking node-empty and scheduling further migrations,
cancel before/after send, CP restart/reaper convergence, no auto-evacuation on
node health failure, maintenance force+reason behavior, audit/observability,
no HA/auto-failover claim.

## 5. Deferred tracks

- **O3 bounded nested-KVM lab qualification (ADR-053):** requires exact merged
  artifacts and the nested-KVM lab; tokens remain false/unadvertised. Evidence
  must cover online resize/disk attach/NIC attach guest presentation,
  retry/partial/ambiguous/restart semantics, and no VM downtime. **Recorded
  gate blocker (2026-12-24 investigation):** on exact merged production
  binaries the three CP/BFF online gates are hardcoded `false` in production
  constructors with no config/env/CLI switch, and agents advertise no online
  tokens, so positive CP/BFF-gated O3 cannot run without a reviewed
  lab-only-enablement decision. Direct agent gRPC can reach the ungated
  Core/runtime online handlers (with exact lab Core/stord state) for honest
  direct-agent/Core-runtime evidence only, not CP/BFF-qualified evidence.
  Do not silently patch production binaries and call them exact artifacts;
  resolve the lab gate-enablement ruling before the O3 positive lane.
- **O4 token enablement/UI/CLI/docs:** only after O3 evidence.
- **B4 live CPU/memory (#1204):** separate bounded plan from ADR-052.
- **rc.23 Stage C:** continue observation only; earliest close 2027-01-08,
  preferred 2027-01-17; no release/tag/host mutation.

## 6. Validation, review and PR gates

For each implementation branch:

1. Targeted validation first: `cargo fmt --all -- --check`, `cargo check -p
   <affected packages>`, targeted tests, `cargo clippy -p <affected packages>
   --all-targets -- -D warnings`.
2. Migrations: `python3 -B -m unittest tests/test_migrations_immutable.py`
   and confirm every new hash is pinned.
3. Proto/docs: workspace build regeneration check, `buf lint`/`buf breaking`
   when proto changes, `make docs-check`, `git diff --check`.
4. Before opening/updating PR, run full repository gates: `cargo nextest run
   --workspace --no-fail-fast`, `cargo test --workspace --doc`, `cargo clippy
   --workspace -- -D warnings`, `cargo fmt --all -- --check`, UI build only if
   UI touched. Record exact commands/results in the PR body.
5. Run a read-only review loop on each branch diff against its base covering
   correctness, authority boundaries, capability/fail-closed truthfulness,
   migration immutability, idempotency/CAS/rollback/failure-ambiguity
   semantics, test quality and scope. Fix every finding and re-review until
   `NO FINDINGS`.
6. Run the forbidden-closing-keyword grep before every commit, push and PR.
   Use `Refs #N` only.
7. Open one PR per WP (T0 plan PR, T1 P7-5 PR, T2 stacked P7-6 PR). Do not
   merge without separate instruction. Append results to §7 when PRs open.

## 7. Execution log (append-only)

| Date | Track/WP | Outcome | PR / issue | Notes |
|---|---|---|---|---|
| 2026-12-24 | T0 plan | Plan recorded against `origin/main` `cd84777e`; O2c/outcomes already merged | — | Next slots Core 0018 / CP 0108 |
| 2026-12-25 | T1 P7-5 | Implemented and validated on the explicit Core lane; review loop `NO FINDINGS` after fixes; PR #1263 opened against `main` (not stacked): https://github.com/o3kio/chv/pull/1263 | #871 / #1050 row 5; PR #1263 | Additive proto `ObserveVmCoreState`, `MigrateVmRequest.destination_vm_definition_json = 12`, `GetOperationStatusResponse.migration = 4`; Core `0018_migration_destination_staging.sql` and CP `0108_core_managed_migration_orchestration.sql` only (both pinned). CP lane/authority-selected fail-closed admission with synchronous read-only preflight and atomic accepted/fences (no Pending window, no silent legacy fallback), uniform-epoch tickets and staging dispatch, durable observation/receiver-ready/cutover/activation proof, guarded placement CAS, owner-scoped pre-send cleanup/tombstone, restart requeue + liveness refresh, lane-aware cancel/reaper and legacy-isolated orphan sweep; legacy shared state machine unchanged. Validation: `cargo nextest run --workspace --no-fail-fast` 6740 passed/33 skipped on latest fix commit `2697b1c0`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo fmt --all -- --check`; `cargo test --workspace --doc`; `python3 -B -m unittest tests/test_migrations_immutable.py` 15 tests OK; `make docs-check` OK; `cargo build --workspace` OK with clean regeneration tree; `git diff --check origin/main..HEAD` clean; forbidden closing-keyword grep clean; `buf` unavailable in PATH. Non-claims: no KVM/lab/release qualification, no HA/auto-failover/self-healing/E09, no legacy authority deletion, #1050 remains OPEN/NO-GO, row 5 not closed, P7-6 drain/re-home pending. PR based on `main` (not stacked). |
| 2026-12-26 | T2 P7-6 | Implemented and integrated on stacked P7-6 branch through code commit `93569f9b`; review loops `NO FINDINGS` after fixes; stacked PR pending | #871 / #1050 row 6 | Additive CP `0109_node_rehome_plans.sql` only (no Core `0019`; pinned in `tests/fixtures/immutable-migrations.sha256`; never edited `0108`). Durable `NodeRehomeRepository` plan/entry store with immutable identity/binding fences, one unresolved plan per node, one in-flight entry per plan, CAS generations, idempotent replay/conflict refusal, explicit Blocked/NeedsAttention/resolve/resume/cancel rules, fresh node-empty proof completion, bounded actionable convergence cursors, and convergence validation against linked P7-5 Core migration rows/proofs. Strict read-only single-source `node_rehome_preflight.rs` evaluator plus pinned dispatch revalidation before ticket preparation/source send (capacity, exact `cpu_baseline`, source `TenantReady`/`Draining` or source scheduling-paused allowance, strict `TenantReady` non-paused schedulable destination, leases, network, anti-affinity, conflict, shared checks, fail-closed refusals; explicit targets never fall back). Core-managed `NodeRehomeService`/lifecycle `drain_node`/`enter_maintenance`: explicit bounded plan only from core-managed DrainNode, no auto-evacuation, per-VM refusal leaves VM running, `allow_workload_stop` explicit `StopVm` only, fresh node-empty Completed proof leaving node `Draining`, sticky scheduling-blocking `NeedsAttention`, safe pre/post-send cancel, receiver-ready/post-send refusal as `MIGRATION_CUTOVER_UNKNOWN` parked `NeedsAttention` without rollback/stop/retry/legacy fallback, `enter_maintenance(force)` non-empty reason + unresolved active plan/attention/in-flight gate, bounded convergence pagination with per-tick dedupe and store-error propagation, per-plan drive failure isolation, allowlisted audit and canonical metrics with drain success duration only on verified completion. Reaper observes existing plans after stuck-migration reap and before lane-aware orphan sweep; orchestrator drives existing plans after reap/liveness and before operation claims; bootstrap wires one shared service to both while preserving restart recovery before listener/workers; recovery never creates plans or auto-evacuates. BFF `GET /v1/nodes/{node_id}/rehome` truthful read-only bounded/redacted status. Validation at `93569f9b`: `cargo nextest run --workspace --no-fail-fast` 6944 passed / 33 skipped; `cargo test --workspace --doc`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo fmt --all -- --check`; `cargo build --workspace`; migration immutability 15 tests OK; `make docs-check` OK (43 tests + link checks); `git diff --check`; forbidden closing-keyword grep clean. Focused evidence: store re-home 17, preflight 26, service node_rehome_tests 20, convergence 9, migration_reaper 54, orchestrator 288, bootstrap startup invariant 1, BFF 8 integration + 2 unit. Review loops for foundation/BFF/docs/service/recovery/fixes returned `NO FINDINGS`. Non-claims: no HA/auto-failover/self-healing/E09, no lab/release/KVM qualification, no operator enablement/runbook completion, no legacy deletion, no UI #1210 work; #1050 remains OPEN/NO-GO and row 6 remains Open, legacy drain/reconcile unchanged. |
