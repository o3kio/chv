# Day-2 Phase B next execution plan (stabilize B1, implement B2 and B3 step 1)

**Status:** execution plan (2026-12-23), recorded before implementation.

**Baseline:** `origin/main` at `ea8dc38c3e0add5540da5bc5cc155ad451125d04`
(PR #1223 merged). Working plan branch `docs/next-phase-day2-b2-b3` in
`/root/chv-next-plan`.

**Predecessor plan:**
[`2026-12-22-vm-day2-operations-and-ergonomics-plan.md`](https://github.com/o3kio/chv/blob/docs/vm-day2-ergonomics-plan/docs/plans/2026-12-22-vm-day2-operations-and-ergonomics-plan.md)
(unmerged reference branch; §8 defines B1 step 1). The current plan records the
next bounded execution batch and does not replace the authoritative design or
retirement matrix.

## 1. Scope, invariants and non-claims

This batch stabilizes the open B1 step 1 PR and implements the two independent
remaining Phase B step-1 capabilities (B2 metadata and B3 offline attached-disk
resize). C1b CLI verbs are deferred until their B1/B3 API dependencies are on
`main`.

| Track | Work package | Issue | Branch / worktree | Mode |
|---|---|---|---|---|
| T0 | B1 step 1 stabilization and review corrections | #1201 (PR #1224) | `feat/day2-b1-network-attachments` / `/root/chv-b1` | Correct existing branch, update PR #1224 |
| T1a | B2 VM metadata (rename, description, labels) | #1202 (#1050 row 7) | `feat/day2-b2-vm-metadata` / `/root/chv-next-b2` | Fresh worktree from `origin/main` |
| T1b | B3 step 1 offline attached-disk resize | #1203 (#1050 row 16) | `feat/day2-b3-offline-attached-resize` / `/root/chv-next-b3` | Fresh worktree from `origin/main` |
| T1c | C1b CLI NIC and `vm disk resize` verbs | #1205 | deferred | Only after B1 (#1224) and B3 merge |
| T2 | Bounded nested-KVM lab qualification | #480, #869, #870, #866, #871 | deferred | `/tmp/opencode/lab` only; requires merged artifacts |
| T3 | P7-5/P7-6 Core migration handover continuation | #871, #1050 rows 5/6 | deferred | separate later batch; handover baseline needs rebase to 0017/0105 |
| T4 | rc.23 Stage C operations | #1050 / release status | observation only | no release mutation |

Hard invariants for every WP:

- Do not commit to `main`. Use one branch/worktree per WP from current
  `origin/main` unless explicitly listed as T0 updating existing PR #1224.
- Commit messages and PR bodies use `Refs #N` only. Never put a closing keyword
  before an issue reference; grep before every commit/push/PR.
- Preserve release invariants: do not modify `release/0.4`, tags, assets, or
  host rc.23 services/configs/data; do not tag stable `v0.4.0`; Stage C stays
  open and time-gated.
- Keep #1050 OPEN/NO-GO. No legacy authority deletion, no second authority
  path, and no capability overclaim beyond the tested step-1 scope.
- Phase B is high risk: each PR must carry the high-risk disclosure and linked
  verification evidence required by `CONTRIBUTING.md`, and update the matching
  `docs/specs/ops/legacy-authority-retirement.md` row only with real evidence.
- New SQL migrations are additive, never edit a pinned migration, register Core
  migrations in `crates/cellhv-core-store/src/lib.rs`, and pin every new
  migration in `tests/fixtures/immutable-migrations.sha256`.
- Never hand-edit `gen/rust`. If `/proto` changes, regenerate via workspace
  `cargo build` and commit only the refreshed generated output as part of the
  normal build workflow.
- UI mutations must go through `mutateWithRefresh()`; page components must not
  call `refreshAll()` or `invalidatePattern()` directly. Keep Svelte
  components under the size guard.
- Metadata changes must never touch the VMM or restart a VM. B3 step 1 is
  stopped-VM only; online resize, guest filesystem growth automation and
  running-VM hot-plug remain out of scope.

### Migration slot reservation

To prevent collisions between independently branched WPs:

| Branch | Core migration | CP migration |
|---|---|---|
| B1 PR #1224 | `0017_network_attachment_operations.sql` | `0105_vm_nic_addressing_unique.sql` |
| B2 #1202 | none on the independent branch: journal the effect outside `operation.request` using existing Core journal storage (e.g. operation-scoped existing `events` row/payload exposed on the read path). If a new Core migration is truly required, B2 must wait/rebased on merged B1 `0017` before allocating the next sequential number; never skip 0017 | `0106_vm_metadata.sql` (rebased/merged only after B1's 0105; B2 cannot merge before PR #1224) |
| B3 #1203 | none planned (widen existing `ResizeVolume`) | none planned |

Core's custom migrator applies only `version > PRAGMA user_version` and
requires the schema ledger to exactly match the registered ordered `MIGRATIONS`
list, so a Core migration numbered past the unmerged B1 `0017` must never be
applied on a `0016` base (it would later skip `0017` or fail validation; B1's
`0017` also rebuilds `operations`). B2's independent branch therefore uses no
new Core migration. B2's CP `0106` is only merge-eligible after PR #1224
(`0105`) is merged and B2 is rebased onto that `origin/main`; do not merge B2
before PR #1224. If implementation evidence requires a migration on B2/B3
beyond this table, stop and update this plan before adding it; never reuse or
skip a reserved version.

## 2. Track 0: stabilize B1 step 1 (PR #1224, issue #1201)

**Observed baseline:** PR #1224 is open and mergeable; `Rust coverage` (run
`51296257741`) failed with 15 failing tests in `chv-agent-runtime-ch` and
`chv-nwd-core` (stopped-VM network attach/replace/detach, legacy id-less
network operations, nwd topology teardown/detach). UI, BFF route, E2E and
package checks passed.

**Worktree:** existing `/root/chv-b1`, branch
`feat/day2-b1-network-attachments` at `1fa81175` on top of `origin/main`
`ea8dc38c`. Confirm clean before editing.

**Scope:**
1. Run the failing targeted tests locally and identify whether each failure is
   a product defect, stale fixture/assertion, or environment-dependent test.
   Fix product behavior and tests truthfully; do not weaken assertions or skip
   tests to make coverage pass.
2. Run a read-only review of the full branch diff against `origin/main`
   covering Core validation/idempotency/CAS, stopped-only CP admission,
   nwd/port rollback invariants, BFF authz/audit, UI disabled-state
   truthfulness and e2e coverage, migration pinning, retirement row 8, and
   docs. Fix all findings and re-review until `NO FINDINGS`.
3. Run targeted tests and the workspace validation gates listed in §4. Push to
   the existing PR branch and update PR #1224 evidence; do not merge.

**Done when:** the previously failing tests pass, review loop is clean,
workspace checks/coverage prerequisites pass locally, and PR #1224 reflects the
final validation evidence.

## 3. Track 1: independent B2 and B3 step 1 implementation

Both WPs start from `origin/main` in separate worktrees and are implemented by
bounded subagents in parallel. T0, T1a and T1b touch disjoint worktrees.

### 3.1 T1a — B2 rename, description and labels (#1202, #1050 row 7)

**Goal:** an operator can rename a VM, edit its description and labels from
Core authority without touching the VMM, via BFF, UI and CLI; inventory search
matches labels; a rename appears in the tree, inventory and detail page without
reload through existing A1/task refresh.

**Design contract (verify line numbers at execution start; do not guess):**
- **Core types/authority:** add optional `display_name`, `description`, and
  `labels` (`BTreeMap<String, String>` or equivalent JSON-compatible map) to
  Core `VmDefinition` with serde defaults for backward compatibility, explicit
  raw-deserialize support, and validation (bounded length/charset; label keys
  and values bounded and safe; reject control characters/overlong values).
  Keep immutable `name`/ID semantics intact; metadata updates must not change
  ID, topology, boot, cloud-init, compute, tuning or vsock. Extend existing
  `MutationCommand::UpdateVm` validation to permit metadata-only changes
  alongside existing compute-only changes, rejecting all other immutable field
  changes. Preserve CAS through `resource_version`/`expected_generation` and
  ensure metadata changes are journaled as `UpdateVm` operations. New optional
  `VmDefinition` metadata fields must serialize omitted when absent/default
  (`skip_serializing_if`/documented equivalent) so a pre-B2 `UpdateVm` request
  canonicalizes identically to its stored pre-B2 request and still replays.
- **Executor/runtime:** add an explicit metadata-only execution path. Capture
  the authoritative effect classification at Core acceptance before the store
  overwrites the stored definition: compare target vs stored `current.compute`
  and metadata. The journaled target `definition` alone cannot distinguish
  metadata-only from compute resize because acceptance already overwrites the
  stored definition before dispatch, and the classification must not perturb
  the canonical request/fingerprint comparison performed by
  `resolve_idempotency`. Store the classification in a replay-safe additive
  Core journal location outside `operation.request` without a new migration on
  the independent branch (for example an operation-scoped existing `events`
  row/payload written atomically at acceptance and returned through the
  operation-journal read path for executor/runtime), with legacy rows lacking
  it falling back to the existing compute path. If no existing journal storage
  can carry it atomically, stop B2 implementation until PR #1224 with Core
  `0017` is merged, rebase onto `origin/main`, and add the next sequential Core
  migration rather than applying `0018` over `0016`. Reject inconsistent
  classification fail-closed. In `core_runtime.rs` (which
  currently calls `update_vm_compute` unconditionally), when the authoritative
  classification proves compute unchanged and only metadata changed, converge
  without calling `adapter.update_vm_compute`, without reading Cloud Hypervisor
  `vm.info`, and without writing/removing `vm-config.json` or tearing down a
  VMM. Keep compute resize behavior unchanged for stopped/running VMs, add
  regression tests that a pre-B2 `UpdateVm` request without metadata or
  classification fields retries/canonicalizes unchanged, and add
  unit/integration tests proving metadata-only updates never invoke the
  VMM/runtime adapter or config write path and old journals lacking the
  classification still use the legacy path.
- **CP:** add an additive CP migration `0106_vm_metadata.sql` adding
  description/labels storage to `vms` and recreating the `live_vms` view per the
  frozen-column-list rule; pin the migration hash. Extend the CP desired-state
  repository/lifecycle mutation path and additive proto contract as needed so
  metadata updates are authorized, journaled and durably reflected in the CP
  projection (`vms.display_name`, description, labels) with audit and retry
  semantics consistent with existing VM mutations. Scope the agent fragment
  reconciliation path (`reconcile.rs` / `UPSERT_VM_SQL` in `desired_state.rs`)
  so a later `apply_vm_desired_state` fragment does not reset operator
  `display_name` to the fragment VM ID or clobber description/labels; preserve
  metadata through the fragment contract or an explicit coalesce, and add a
  regression test that agent reconciliation after rename keeps metadata. Do not
  create a CP-only authority effect on core-managed nodes; keep legacy behavior
  truthful.
- **BFF:** add the metadata mutation route (consistent with existing
  `/v1/vms/...` POST style) with operator/admin authz, VM ownership check,
  payload validation (name charset matching display-name rules; description and
  label limits), audit ticket, typed error relay and truthful accepted task
  response. Extend VM list/detail queries and JSON types to return description
  and labels and add a label filter (and keep `query` search over name/id/node
  while adding label matching or documented label filter) without breaking
  existing list/sort contracts. Invalidate VM list/detail caches on mutation.
- **Inventory search:** extend existing search/query filtering to match labels
  and update UI command-palette/inventory search expectations as appropriate;
  no false claim that label search works if only server-side list filter does.
- **UI:** inline rename in the VM detail header (or the existing header action
  surface), description editing and a labels editor using
  `mutateWithRefresh()`; disabled/pending/error states truthful; no direct
  refresh calls; keep components under the size guard. Ensure rename propagates
  to the sidebar tree, inventory and detail through the existing refresh/task
  mechanisms without reload.
- **CLI:** add `chvctl vm set --name/--description/--label k=v` (support
  repeated labels and a documented way to clear description/labels if
  supported; reject malformed labels before send) using the CLI client
  abstraction and existing output/`--wait` conventions where applicable.
  Extend `cmd/chvctl/tests/contract.rs` to assert route and body.
- **Docs/evidence:** update retirement row 7 with exact metadata scope and
  remaining limitations; update any relevant component/API docs; PR discloses
  high-risk Core/lifecycle changes and links validation evidence.

**Tests:** Core validation/CAS/idempotent metadata tests and metadata-does-not-
touch-VMM proof; CP migration/store/lifecycle/admission tests; BFF route authz,
validation, audit and list/detail/label-search tests; UI Vitest payload/editor
tests plus mocked-BFF e2e for rename/labels without reload; chvctl contract
tests.

### 3.2 T1b — B3 step 1 offline attached-disk resize (#1203, #1050 row 16)

**Goal:** on core-managed nodes, an operator can grow a local raw data volume
attached to a VM whose desired and observed power state are both Stopped; stord
grows the volume and the VM sees the new capacity at its next boot. Online
resize and non-local/raw or detached-only regressions remain unchanged.

**Design contract:**
- **Core authority and serialization:** keep `ResizeVolume` growth-only,
  positive bounded size, local backend class and raw qualification unchanged.
  Widen validation and executor admission only to accept an attached volume
  when durable evidence proves the attached VM is Stopped in both desired and
  observed state; fail closed with typed refusal when the VM is missing,
  running, paused, transitioning, or state is ambiguous/unobserved. Preserve
  CAS/generation checks, idempotency replay, owner/volume-kind provenance and
  existing detached tests. Serialize stopped-attached resize against `StartVm`:
  today `ResizeVolume::lock_subjects()` returns only the volume subject while
  `StartVm` uses the VM subject. Carry the durable `attached_vm_id` explicitly
  in the resize command/request (optional/additive, validated against durable
  attachment evidence) and include `OperationSubject::Vm(attached_vm_id)` in
  `lock_subjects()` for attached resize, so runtime execution cannot race a
  start; reject mismatched or supplied-without-attachment VM IDs fail-closed.
- **CP/BFF admission:** relax the exact detached-only refusal in
  `crates/chv-webui-bff/src/handlers/volumes.rs` /
  `crates/chv-controlplane-service/src/bff_mutations.rs` / `lifecycle.rs` /
  `orchestrator.rs` only for the proven-stopped attached case, passing durable
  attachment evidence into the journaled command; retain the Core VM-subject
  lock as the race fence. Keep legacy behavior unchanged and do not create a
  second authority path. Preserve truthful typed errors elsewhere. Do not add a
  CP migration unless evidence requires it; if needed, follow §1 migration
  reservation and stop to update plan first.
- **Runtime/stord and oracles:** after provider/generation checks, allow stord
  volume resize when attachment evidence belongs to a stopped VM. Do not loosen
  the shared `VolumeInUseOracle::any_attachment` used by delete/snapshot gates
  (`core_runtime.rs`, `chv-agent-core/src/resources.rs`); add a distinct
  per-purpose predicate/result that exposes attachment ownership/power-state
  evidence for resize while `any_attachment` remains fail-closed for
  destructive gates. The in-memory side-effect check at `core_runtime.rs` must
  distinguish an active/resident attachment handle from a stopped VM projection
  and still refuse active handles/sessions or running/paused VMs. Never hot-plug
  or call `vm.resize-disk` in step 1. Ensure retry/recovery after stord success
  remains idempotent and does not corrupt the VM/volume projection. Add
  runtime/executor unit tests covering stopped attached success, running/paused
  and active-handle refusal, delete/snapshot `any_attachment` regression, and
  failure/retry behavior.
- **UI:** enable Resize in Hardware → Disks for attached local raw volumes of
  stopped VMs according to backend capability, show the truthful disabled
  reason while running or unsupported, preserve the existing volume-page path,
  and include the note that guest filesystem growth is the operator's job.
  Use `mutateWithRefresh()`; add Vitest/e2e coverage for enabled/disabled and
  payload.
- **Docs/evidence:** update retirement row 16 to record stopped-attached local
  raw growth-only qualification while non-local and online remain open; update
  relevant component/UI docs; PR includes high-risk disclosure and evidence.

**Tests:** Core validation/accept/refusal tests; CP admission/dispatch/replay
tests (stopped attached accepted, running attached refused, detached behavior
preserved); runtime mock/stord tests; BFF/UI tests; relevant e2e. `chvctl vm
disk resize` remains deferred to C1b.

### 3.3 Deferred after dependencies

- **C1b (#1205):** POD-bound worktree from whichever `origin/main` includes
  both #1224 and B3; implement `vm nic list|add|remove|set` against B1 routes
  and `vm disk resize` against B3, contract-tested with existing `--wait`
  conventions. Do not start or stack before both dependencies are merged
  unless instructed to stack explicitly; this plan does not stack PRs.
- **B3 step 2 online resize and B1 step 2 live NIC hot-plug:** require nested-
  KVM lab evidence and capability gating; out of scope.
- **B4 live CPU/memory implementation (#1204):** later track after ADR-052.
- **Lab/P7-5/P7-6/rc.23 Stage C:** no changes in this batch; continue only
  bounded observation/planning safely outside host release services.

## 4. Validation, review and PR gates

For each implementation branch:

1. Run the cheapest targeted validation first:
   - Rust: `cargo fmt --all -- --check`, `cargo check -p <affected packages>`,
     targeted tests, `cargo clippy -p <affected packages> --all-targets -- -D warnings`.
   - UI: `cd ui && npm run check && npm test`, focused Playwright e2e specs,
     `npm run build` (including size guard).
   - Migrations: `python3 -B -m unittest tests/test_migrations_immutable.py`
     (the repository CI invocation) and confirm every new migration hash is
     pinned.
   - Proto/docs checks if touched: workspace build regeneration check and
     documentation link checks.
2. Before opening/updating PR, run the repository full gates required by
   `AGENTS.md`: `cargo nextest run --workspace --no-fail-fast`,
   `cargo test --workspace --doc`, `cargo clippy --workspace -- -D warnings`,
   `cargo fmt --all -- --check`, UI build, plus task-specific checks. Record
   exact commands and results in the PR body.
3. Run a read-only review loop on each branch diff against its base covering
   correctness, authority boundaries, migration immutability, authz/audit,
   rollback/idempotency/CAS, UI accessibility and truthfulness, test quality
   and scope. Fix every finding and re-review until `NO FINDINGS`.
4. Run the forbidden-closing-keyword grep before every commit, push and PR.
   Ensure commit messages and PR bodies use `Refs #N` only.
5. Open one PR per WP (T0 updates existing PR #1224) only after review fixes
   are complete. Do not merge without separate instruction. Append results to
   §6 execution log when PRs open.

## 5. Known context and risks

- PR #1224's coverage job failed on test failures, not merely coverage
  percentage; treat those failures as P0 for T0. Branch already has Core 0017
  and CP 0105 pinned; keep them immutable.
- A4 UI's optional `expected_generation` is currently ignored by the BFF and
  provides no CAS protection; B2 must not repeat that: metadata mutation must
  enforce real CAS/idempotency at Core and report conflicts truthfully.
- C2 CLI currently rejects `--label` because VM schema/BFF lacked labels; B2
  must wire CLI tests so rejection is replaced only where backend supports it.
- P7-5/P7-6 handover baseline says Core migrations through 0016 and CP through
  0103; PR #1224 advances to 0017/0105, so any later handover rebase must update
  its baseline and pins before implementation.
- Do not run broad discovery or inspect generated/target output; stay in the
  scoped files named above and expand only on code/test evidence.

## 6. Execution log (append-only)

| Date | Track/WP | Outcome | PR / issue | Notes |
|---|---|---|---|---|
| 2026-12-23 | plan | Next execution plan recorded against `origin/main` `ea8dc38c`, reviewed to `NO FINDINGS` | PR #1225 | No product/runtime change; plan PR opened after review loop |
| 2026-12-23 | T0 B1 step 1 | Fixed 15 CI-failing runtime/nwd tests hermetically and legacy seed-only CIDR/prefix recovery bugs; review loop to `NO FINDINGS`; merged to `main` | PR #1224 (`7aa7cde5`), `Refs #1201` | Commits `7f987ea1`, `3386945b`, `f7a7ef11`; workspace `6479` tests passed; PR #1224 merged during batch, so B2/B3 rebased onto `7aa7cde5` |
| 2026-12-23 | T1a B2 | Implemented metadata updates, label search, CP migration `0106`, BFF/UI/CLI; two review findings fixed; post-rebase review `NO FINDINGS`; PR opened | PR #1227, `Refs #1202` | Rebasing onto merged B1 resolved B1/B2 overlaps and CP `0105`→`0106` ordering; workspace `6501` tests, UI `180 files/1673 tests`, focused `vm-metadata` e2e `4 passed` |
| 2026-12-23 | T1b B3 step 1 | Implemented offline attached local raw resize; review loop `NO FINDINGS`; rebase conflict with B1 test fields fixed; post-rebase review `NO FINDINGS`; PR opened | PR #1226, `Refs #1203` | Commit `9a27cd21`; workspace `6492` tests, UI `177 files/1674 tests`, Hardware→Disks e2e `7 passed` |
| 2026-12-23 | T1c/T2/T3/T4 | Deferred/unchanged | — | C1b awaits merged B1/B3 routes; lab/P7-5/P7-6/rc.23 Stage C unchanged, #1050 stays OPEN/NO-GO, no release/tag/host mutations |
