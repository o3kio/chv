# E08 — offline local→NFS volume migration

**Status:** ported onto `origin/main` `21905dc7` as the P6-1 slice
(`#893`/`#870`). Hermetic unit and contract verification is complete for the
ported slice and its recovery/portability fixes. The 3-node KVM + NFS-server
lane, the 5-node capacity-contention lane, and the cross-host/different-mount
path runtime lane required by epic §9 were **not run** in this environment
(see "Not run").
**Program:** `cluster-1.0`
**Epic:** [E08](../../plans/epics/cluster-1.0/E08-volume-migration.md)
**Normative procedure:** [`nfs-shared-storage-spec.md` §5.7](../../specs/cluster/nfs-shared-storage-spec.md)
**ADRs:** [ADR-031](../../specs/adr/031-shared-storage-migration-substrate.md),
[ADR-004](../../specs/adr/004-storage-datapath.md)
**Capability claim:** none. This is an **offline** copy. It requires a
detached volume, keeps the source authoritative until the destination copy is
verified and committed, and refuses attach/VM-start for the duration. It is
not a zero-downtime path and is not production-qualified by these tests.

## Environment

| Field | Value |
|---|---|
| Source | branch `feat/p6-e08-migration-recovery` (port of `origin/feat/e08-volume-migration` `c53d4a02` onto `origin/main` `21905dc7`) |
| OS | Linux container host, one kernel |
| Rust | workspace `rust-toolchain.toml` pin |
| Database | SQLite in-memory through `run_migrations` (unit), plus the file-backed CP migration `0103_volume_migrations.sql` |
| NFS server | **none** — no real export was mounted for these tests |
| KVM | **none** — no nested-KVM hypervisor or guest was booted |
| CP + 3-node / 5-node | **not available** in this environment |
| `buf` | **not installed** — `buf lint` / `buf breaking` could not run; proto regeneration was performed by `cargo build` |

## What landed

| Layer | Change |
|---|---|
| stord (`chv-stord-core`) | `CopyVolume`, status, cancel, commit (`renameat2(RENAME_NOREPLACE)` with `link(2)` fallback), close, and reaper `DestroyVolumeCopy` over the temp-only `{mount}/{volume_id}.migr-{op8}.img` path. `CommitVolumeCopy` now accepts `volume_id`, `temp_locator`, and `expected_digest`; when its in-memory task was lost to a restart, it verifies the export and digest and either adopts a matching committed final read-only, renames a matching verified temp, or refuses a mismatch/missing artifact while preserving files. |
| agent (`chv-agent-core`) | Carrier for start/status/cancel/commit/close and a `DestroyVolumeMigration` relay to `StordClient::destroy_volume_copy`. On start the agent derives the source volume and temp locators from its own export configuration; export identity is CP-supplied (D-E08-10). Commit derives the final locator from that same export identity and forwards the journaled temp locator/expected digest; destroy relays the journaled temp locator for reaping. Coded stord refusals (including `VOLUME_MIGRATION_DESTINATION_EXISTS`) are mapped to typed `Precondition` where contract-coded; other stord failures remain retryable `BackendUnavailable`. All six E08 RPCs are classified as shared carve-out CP-journaled storage carriers in the Row 8/9 disposition table and remain reachable in `core-managed` mode (the CP owns the operation row, journal, and lease; legacy bodies retained; no Core-native byte-copy operation is claimed). |
| CP service | New `volume_migration` module: read-only preflight (§5.7 step 1), one `BEGIN IMMEDIATE` operation + journal row (step 2), destination `held` write lease (step 3), start/progress (step 4), digest compare (step 5), commit + single-transaction class/format/generation/`export_ref` swap (step 6), rollback/terminalisation (step 7), attach/start guards (step 8), and a dedicated `VolumeCopyReaper` (step 9). Accept re-resolves and journals the `#1099` portable `export_ref`/canonical identity; accept-time `AttachVolume` and `StartVm` guards refuse before journaling; `start`/`advance` converge a missing accept-crash lease deterministically and refuse foreign/fenced authority; owner-facing status/errors redact host paths to basenames. |
| CP storage | `cmd/chv-controlplane/migrations/0103_volume_migrations.sql`: durable `volume_migrations` journal with `export_ref`/`export_identity`, digests/locators, lease epoch, and temp-destroyed marker plus a partial unique index admitting only one non-terminal row per volume. Pinned in `tests/fixtures/immutable-migrations.sha256` (`32d01228d023154cee2372af6148670aaf66147da0dd07bd801da09d0fcfe612`). The resolver exposes typed `ExportResolveError`/`ExportUnavailableCode`. |
| Proto / wire | `CommitVolumeCopyRequest` carries `volume_id`/`temp_locator`/`expected_digest`; `CommitVolumeMigrationRequest` carries `temp_locator`/`expected_digest`; `DestroyVolumeMigration` added to `control-plane-node.proto`. Generated crates rebuilt via `cargo build`; no generated file hand-edited. `chv-errors` attaches the contract refusal code as gRPC response metadata (`chv-refusal-code`) and the CP recovers it so a relayed `VOLUME_MIGRATION_*` refusal terminalises instead of being flattened to `Internal` and retried. |
| BFF | `POST /v1/volumes/migrate` and `POST /v1/volumes/migration-status`; `MutationService::{migrate_volume,volume_migration_status}` with a default `NOT_IMPLEMENTED` so unrelated test adapters keep compiling. The accept response is explicit that the operation is offline. Status accepts optional `operation_id` and filters the row by both operation and volume id. Export resolver errors map through typed variants (400 unknown/disabled, 409 ambiguous/mismatch, 403 UID mismatch, 503 stale/unmounted, 409/501 contract refusals). |
| CLI | `chvctl volume migrate <volume_id> --to-class nfs [--expected-generation N] [--export-ref ID] [--wait]` and `chvctl volume migration-status <volume_id>`. Without `--expected-generation` the migrate verb reads the current generation from `/v1/volumes/get` (the same rule-10 pattern as `volume delete`); `--wait` polls `migration-status` by the accepted `task_id` operation id, exits non-zero on a terminal failure, and fails rather than returning success if it never observes a terminal phase. |
| Control loop | The orchestrator dispatch arm only starts/replays the copy and returns; `advance_volume_migrations()` advances progress/verification/commit/close each tick. `MigrateVolume` is in the 7200 s stuck-operation bucket, so the generic reaper can reset it after that window; re-dispatch is idempotent (the journal's one-live-copy row and generation-scoped key make a second dispatch converge rather than start a second copy). |

### Design refinements recorded honestly

1. **Idempotency key.** The spec names `migrate-volume-{volume_id}`. The
   implementation scopes the key to the intent generation
   (`migrate-volume-{volume_id}-{expected_generation}`), matching the
   lifecycle journal's `{operation}:{node}:{resource}:{generation}`
   convention. Without the generation the key is exhausted after the first
   terminal attempt: a completed copy bumps `volume_desired_state`, and a
   failed copy would be permanently unreplayable. A terminal row with the
   same generation is retried under a fresh `:attempt-{short-id}` suffix; the
   partial unique index still admits only one live attempt per volume.
2. **No CP locator composition.** The CP never mounts the export and never
   composes a path. It journals the absolute temp/final locators the agent
   reports only for reaping/recovery, and stord re-validates the temp basename
   and export identity. Owner-facing status/errors replace journaled temp,
   final, expected, and mount paths with basenames.
3. **Portable placement uses `export_ref`, not `storage_pool_ref`.** Accept
   accepts an optional `export_ref`; omitted is derived from the node's fresh
   raw mount facts matched against the canonical `(server, export_path)` export
   registry, then validated through the E07 resolver in placement mode. The
   journal records `export_ref` and canonical `export_identity`; commit writes
   `volumes.export_ref`. Start re-resolves the journaled linkage and refuses
   unknown/disabled/ambiguous/identity-changed/UID-divergent exports
   fail-closed (stale/unmounted remains retryable). No `storage_pool_ref`
   column or dataset/fsid lineage is invented; the canonical identity is
   linkage only, never proof of underlying dataset rebuild lineage.
4. **Committed-final recovery.** CP persists `committing` plus digests and temp
   locator before the commit RPC. On a stord restart with no in-memory copy
   task, commit recovery validates `{volume_id}.migr-{8hex}.img` and
   `{volume_id}.img` in the same export directory and re-proves the export.
   A final matching the journaled `sha256:` digest is adopted without rewrites;
   a mismatching final is refused and both artifacts are preserved; a matching
   temp is renamed atomically and directory-fsynced. A CP restart between
   rename and swap replays commit and the swap idempotently. A refused swap
   journals the preserved final locator, closes the copy session best-effort,
   and leaves the final untouched; checksum refusals retain both artifacts.
5. **Accept-crash lease convergence.** `accept` commits the journal (pending,
   no lease epoch) then acquires the destination write lease. If it crashes in
   between, `start`/`advance` call the serialized `VolumeLeaseRepository::acquire`
   for the same operation owner, persist the epoch, renew one live row rather
   than creating a second, and refuse a foreign live holder or fenced/suspect
   authority. `terminal_failure` releases only the live lease owned by this
   node and operation id.
6. **Source retained.** Commit changes the class/format/generation/`export_ref`
   on the same `volume_id`; source bytes and the source locator are retained.
   Rollback after commit is an operator-driven reverse locator swap while
   detached, as specified in §5.7 step 7.
7. **Terminal phases.** A clean pre-commit rollback (cancel, capacity/export
   refusal, or stord's own `RolledBack`) journals the row `rolled_back`. A
   checksum quarantine, a post-commit-attempt failure, and the reaper's
   stale-row terminalisation stay `failed`; a rollback whose temp cleanup
   cannot be confirmed becomes `failed`/`VOLUME_MIGRATION_ROLLBACK_INCOMPLETE`.
   The operation is `Failed` in both cases because the intent did not succeed.
8. **Commit-time lease convergence.** `advance` converges and validates the
   destination lease on `committing` retries as well as copy ticks, renewing
   the same epoch before any commit dispatch. A foreign, fenced, or suspect
   lease terminalises the committing row as `failed` without destroying
   artifacts or clearing the operator fence.
9. **Typed destination collision and copy-scoped cleanup.** A commit or
   recovery rename that finds an existing final returns the contract code
   `VOLUME_MIGRATION_DESTINATION_EXISTS` (terminal, never retried as
   `BackendUnavailable`) instead of a bare `ALREADY_EXISTS`. Temp basenames are
   canonical lowercase 8-hex everywhere, and the reaper's missing-task session
   fallback removes only the session owned by that `copy_id`.
10. **Session-fence serialization and accept-time attach guard.** `CopyVolume`
   takes the per-volume session mutation guard across its session check through
   copy-session insertion (the same gate `OpenVolume` and `DestroyVolume`
   hold), and both `CopyVolume` and `OpenVolume` scan every session for the
   volume rather than one arbitrary entry. The CP `AttachVolume` accept path
   also refuses with 409 `VOLUME_MIGRATION_IN_PROGRESS` before journaling while
   an active migration owns the volume, matching the `StartVm` guard.

## Commands run

```bash
cargo fmt --all -- --check
./scripts/check-migrations-unique.sh
CHV_MIGRATION_BASE_REF=origin/main python3 -B -m unittest tests/test_migrations_immutable.py
cargo build --workspace
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo clippy --workspace --all-targets -- -D warnings
make docs-check
git diff --check
# Targeted:
cargo test -p chv-controlplane-service volume_migration
cargo test -p chv-stord-core volume_copy
cargo test -p chv-controlplane-store storage_exports
cargo test -p chv-agent-core e08_volume_copy
cargo test -p chvctl --test contract volume_migrate
# Attempted but unavailable:
(cd proto && buf lint)
(cd proto && buf breaking --against '../.git#ref=refs/remotes/origin/main,subdir=proto')
```

All commands use the pinned toolchain from `rust-toolchain.toml`. The two
`buf` commands failed with `buf: command not found` (`127`) in this
environment. The targeted commands above were run with
`CARGO_BUILD_JOBS=8`.

### Validation results (2026-12-20)

| Check | Result |
|---|---|
| `cargo fmt --all -- --check`, `git diff --check` | passed |
| `./scripts/check-migrations-unique.sh` | passed (no duplicate versions or missing prefixes) |
| `CHV_MIGRATION_BASE_REF=origin/main python3 -B -m unittest tests/test_migrations_immutable.py` | passed (15 tests) |
| `cargo build --workspace` | passed |
| `cargo test --workspace --doc` | passed |
| `cargo clippy --workspace --all-targets -- -D warnings` | passed |
| `cargo nextest run --workspace --no-fail-fast` | passed after the E08 review fixes (`6023 tests run: 6023 passed, 33 skipped`) |
| `make docs-check` | passed |
| `buf lint`, `buf breaking` | **not run**: `buf: command not found` (exit 127) |
| targeted CP/stord/store/agent/chvctl tests listed in Commands run | passed |

The first full `nextest` run caught one integration issue from merging onto
current `main`: the six new E08 agent RPCs were not classified in the Row 8/9
effector disposition table. Review then corrected their composition: NFS is
fenced on legacy, so the CP-journaled migration can only run on `core-managed`
nodes, and the six RPCs are now classified as shared carve-out storage
carriers reachable in `core-managed` (not fail-closed legacy-only effectors).
The completeness/count tests pin the updated 16 fail-closed / 20 Core-routed /
2 executor / 10 explicit-surface split; the composition tests prove the E08
carrier reaches request validation and the stord relay rather than the old
`unimplemented` gate.

## High-risk change disclosure

This slice is submitted as a pull request. Per `CONTRIBUTING.md`, this slice
touches high-risk areas: offline storage migration/data path, a new migration
(`0103_volume_migrations.sql`), and single-writer lease/authority convergence.
Verification evidence is the hermetic unit/contract tests linked by name above
plus the migration immutability/uniqueness checks and full workspace gates
recorded in this file. The real multi-node KVM/NFS and process-kill
qualification lanes remain **unrun** and are listed under "Not run"; no
production-readiness or zero-downtime claim is made.

## Proved by unit/contract tests

### CP accept / journal / lease / guards

| Test | Proves |
|---|---|
| `chv-controlplane-service::volume_migration::tests::accept_journals_one_operation_and_row_and_holds_the_lease` | Steps 1–3: one `MigrateVolume` operation and one journal row, accepted status, derived export identity journaled, positive lease epoch; same-generation replay converges; a changed generation is `StaleGeneration`. |
| `...::accept_refuses_an_attached_source_with_the_contract_code` | D-E08-2: a stopped-but-attached volume is `VOLUME_MIGRATION_SOURCE_BUSY`, and no journal row is left behind. |
| `...::accept_refuses_non_raw_and_non_local_sources` | Non-raw and non-local sources are `VOLUME_MIGRATION_UNSUPPORTED`. |
| `...::accept_refuses_capacity_shortfall_on_the_fully_allocated_size` | §5.7.1: capacity + headroom must fit the fresh export; a sparse-friendly logical size is not enough. |
| `...::second_accept_while_active_is_in_progress` | The partial unique index refuses a second non-terminal journal row for the same volume. |
| `...::attach_and_start_guards_see_the_active_row` | Step 8: attach is refused while a copy is live; a VM with a mid-copy volume is refused a start. |
| `...::accept_time_attach_volume_guard_refuses_before_journaling_an_operation` | Accept-time AttachVolume refuses with 409 `VOLUME_MIGRATION_IN_PROGRESS` and journals no operation while the volume is migrating. |
| `...::accept_time_start_vm_guard_refuses_before_journaling_an_operation` | The `LifecycleServiceImplementation::start_vm` accept path refuses with 409/`VOLUME_MIGRATION_IN_PROGRESS` before writing a `StartVm` operation row. |
| `...::status_json_reports_real_progress_and_terminal_state` | The BFF/CLI status shape reports real bytes, percent, terminal flag, export ref, and sanitized basenames. |

### Blocker 1 — portable export placement

| Test | Proves |
|---|---|
| `...::committed_volume_carries_portable_export_ref_and_resolves_on_another_node` | Omitting `export_ref` derives the canonical registry row from fresh facts; commit writes `volumes.export_ref`; a different node with a different mount path/observed fsid resolves the committed volume via canonical export identity (no fsid/dataset lineage). |
| `...::accept_fails_closed_for_unknown_disabled_ambiguous_and_mismatched_exports` | Accept refuses unknown, disabled, unregistered-derived, mismatched/unmounted, ambiguous canonical rows, and stale facts before journaling anything (stale stays retryable `NFS_FACTS_STALE`). |
| `...::start_terminalises_disabled_export_and_changed_mount_identity` | A disabled export or a remounted/changed identity after accept terminalises fail-closed, releases its own lease, and stores a path-redacted error. |
| `...::start_keeps_stale_facts_retryable_instead_of_terminalising` | Stale mount facts remain pending/retryable with a typed `NFS_FACTS_STALE` backend-unavailable error. |
| `...::typed_export_resolve_errors_map_without_string_splitting` | `ExportResolveError`/`ExportUnavailableCode` map to contract codes/HTTP classes by type, not reason-string prefix splitting. |
| `chv-controlplane-store::storage_exports::tests::*` (19 tests) | Registry CRUD/canonical identity and resolver fail-closed cases for unknown/disabled/deleted/ambiguous/wrong/stale/missing/ineligible/no-class/UID mismatch, and that fsid is ignored without dataset lineage. |

### Blocker 2 — committed-final recovery and replay

| Test | Proves |
|---|---|
| `chv-stord-core::volume_copy::tests::commit_recovery_adopts_a_matching_committed_final_without_a_live_task` | After stord restart loses the copy task, a final whose digest matches the journaled expected digest is adopted without rewriting or truncating it. |
| `...::commit_recovery_refuses_a_mismatching_final_and_preserves_both_files` | A mismatching final fails as `VOLUME_MIGRATION_CHECKSUM_MISMATCH` and neither the final nor the matching temp is deleted/overwritten. |
| `...::commit_recovery_renames_a_verified_temp_without_a_live_task` | A verified temp can be atomically renamed after restart when no final exists, followed by directory durability sync. |
| `...::commit_recovery_refuses_missing_artifacts_and_bad_temp_names` | Missing both artifacts is `NOT_READY`; non-migration and uppercase-hex temp basenames are invalid arguments. |
| `...::commit_renames_the_verified_temp_and_replays_idempotently`, `...::commit_before_verification_is_refused`, `...::commit_never_overwrites_an_unrelated_final_file`, `...::rename_noreplace_never_replaces_an_existing_final` | Existing atomic no-replace commit, verification gate, unrelated-final refusal with terminal `VOLUME_MIGRATION_DESTINATION_EXISTS`, and replay behavior. |
| `...::digest_mismatch_marks_failed_and_quarantines_the_temp` | A mismatch is terminal and never renamed. |
| `chv-controlplane-service::volume_migration::tests::finish_commit_replays_after_cp_restart_between_rename_and_swap` | CP replay after restart between stord rename and CP swap carries the journaled temp/digest, swaps class/format/generation/`export_ref` once, closes the session fence, and completes the operation. |
| `...::finish_commit_swap_failure_preserves_committed_final_and_closes_fence` | A post-rename swap refusal journals the preserved final locator, closes the copy fence best-effort, never destroys the final as a temp, and stays `failed`/`ROLLBACK_INCOMPLETE`. |
| `...::finish_commit_checksum_refusal_keeps_temp_and_final_for_inspection` | A checksum refusal cancels the copy but does not destroy temp/final, leaving both for inspection. |

### Blocker 3 — accept-crash lease convergence

| Test | Proves |
|---|---|
| `...::accept_crash_before_lease_converges_deterministically_in_start_and_advance` | Deleting the lease and nulling `lease_epoch` after journal commit leaves a pending/copying row; both `start` and `advance` re-acquire the same operation's write lease, persist the epoch, and keep exactly one live lease row on repeated convergence. |
| `...::advance_refuses_a_foreign_live_lease_and_leaves_it_untouched` | A different node/operation holding the live lease terminalises our migration as `NFS_LEASE_HELD` and leaves the foreign holder/epoch untouched. |
| `...::advance_refuses_a_fenced_lease_without_clearing_the_fence` | A fenced lease terminalises as `NFS_LEASE_FENCED` and preserves the fence for operator reconciliation. |
| `...::commit_retry_converges_the_lease_and_refuses_a_fenced_epoch` | A `committing` row with a lost lease recreates/persists its epoch before dispatch; a fenced epoch terminalises as `failed`/`NFS_LEASE_FENCED`, leaves the fence intact, and destroys nothing. |
| `...::finish_commit_destination_exists_refusal_is_terminal` | A relayed `VOLUME_MIGRATION_DESTINATION_EXISTS` commit refusal terminalises `failed` instead of leaving the row `committing` until the reaper. |
| `...::commit_swap_replay_requires_a_recorded_final_locator` | A replay cannot accept an already-`nfs` volume swap unless the migration row recorded that final locator. |
| `...::sweep_fail_closes_a_stalled_row_releases_the_lease_and_fails_the_operation` | The reaper terminalises a stalled row as `failed`/`VOLUME_MIGRATION_NOT_READY` and releases its own pre-commit lease so retry is not blocked. |

### Reaper / status / BFF / CLI

| Test | Proves |
|---|---|
| `...::sweep_fail_closes_a_stalled_row_releases_the_lease_and_fails_the_operation` | Step 9: stalled row fail-closed and operation marked `Failed`; own lease released. |
| `...::status_and_terminal_failure_redact_absolute_host_export_paths` | Status, stored migration error, and operation error replace temp/final/expected/mount absolute paths with basenames, including pre-swap expected final paths. |
| `chv-controlplane-service::bff_mutations::tests::volume_migration_errors_map_to_the_documented_http_statuses` | Accept/status closure maps `Precondition`/`LeaseRefused`/`StaleGeneration`/capacity to 409 with contract codes, `Unimplemented` to 501, missing to 404, malformed input to 400. |
| `chv-controlplane-service::bff_mutations::tests::volume_migration_status_filters_by_operation_id_and_volume` | Status lookup honors an explicit operation id (latest vs older row), 404s an unknown id, and cannot return another volume's row. |
| `chvctl` contract `volume_migrate_wait_polls_by_operation_id` | `volume migrate --wait` sends the offline request and polls `migration-status` with the accepted operation id in the status body. |

### stord copy/verify/rollback (existing branch work)

| Test | Proves |
|---|---|
| `...::happy_path_copies_raw_and_reports_equal_digests` | Copy + verification happy path. |
| `...::equal_size_different_bytes_yield_different_cp_visible_digests` | Equal size is not evidence; the CP-visible digests differ. |
| `...::cancel_before_completion_reports_rolled_back_and_keeps_the_temp` | Rollback leaves the temp for the reaper. |
| `...::destroy_copy_temp_reclaims_only_a_valid_temp` | Reaper deletes only canonical lowercase `{volume_id}.migr-{8hex}.img`; a live copy, unrelated file, and uppercase-hex name are refused. |
| `...::remove_copy_sessions_is_scoped_to_the_exact_copy_id` | A stale missing-task destroy removes only its own copy session; a newer copy's session fence survives. |
| `...::copy_refuses_when_any_non_copy_session_is_open` | A non-copy session for the volume refuses a new copy with `VOLUME_MIGRATION_IN_PROGRESS` even when a stale copy session is also present, and creates no temp. |
| `...::open_refuses_when_any_copy_session_is_live` | OpenVolume scans every session for the volume and refuses while any live copy session is present. |
| `...::destination_outside_the_export_is_refused`, `...::existing_temp_is_refused_with_already_exists` | Path/export fences. |
| `...::same_copy_id_replays_the_existing_status`, `...::a_second_copy_id_for_a_live_volume_is_refused_as_busy` | Restart-safe replay and one-writer fencing. |
| `...::qcow2_source_is_refused_as_unsupported`, `...::unknown_digest_algorithm_is_refused_not_misread` | Source/digest validation. |

### Agent carrier

| Test | Proves |
|---|---|
| `chv-agent-core::agent_server::e08_volume_copy_tests::derives_the_temp_and_source_locators_from_the_export_identity` | The agent, not the CP, derives `{mount}/{volume_id}.migr-{op8}.img` and the source locator. |
| `...::the_temp_tag_is_deterministic_for_one_operation` | Replayed dispatch converges on the same temp. |
| `...::refuses_an_unpermitted_target_or_source_class` | Only local raw → nfs is accepted. |
| `...::refuses_a_copy_without_the_export_identity_or_a_lease` | Missing identity/lease fails before stord. |
| `chv-agent-core::agent_server::tests::core_managed_e08_volume_migration_carrier_is_reachable` | All six E08 RPCs pass the `core-managed` carrier gate into request validation (`InvalidArgument`, never `Unimplemented`). |
| `...::core_managed_migrate_volume_passes_the_gate_into_stord_relay` | A valid E08 copy request on a `core-managed` node reaches the stord relay (`Unavailable` on the absent test socket), proving the shared carrier composition is not dead. |
| `...::phase_names_are_stable_for_the_journal` | Status phase strings are stable for CP state transitions. |

### Error transport

| Test | Proves |
|---|---|
| `chv-errors::...` refusal-code metadata test | A `ChvError::Precondition` keeps its contract code on the gRPC status metadata, so the CP does not string-match or retry a deterministic refusal. |
| `chv-controlplane-service::node_client::tests::with_timeout_recovers_the_relayed_contract_refusal_code` | The CP recovers that code from a relayed `FAILED_PRECONDITION` status and returns a typed `ChvError::Precondition`. |

## Not run (and who owns it)

| Lane | Why not run | Owner |
|---|---|---|
| 3-node nested-KVM copy + re-attach/start on a second node over a real NFS export (including different node mount paths) | No hypervisor/KVM or NFS server in this environment; no multi-node runtime | P6-5 / E08 integration lane / E13 qualification |
| 5-node concurrent copies under export capacity pressure | Same | E08 / E13 |
| Kill/restart the real CP+agent+stord processes mid-copy and between rename/swap over a real NFS mount | No multi-process cluster or NFS server here; hermetic stord/CP recovery tests cover the logic, not the real composition | P6-5 / E08 integration lane |
| Measured copy timing and real checksums against a real volume | No real datapath | E08 evidence refresh on the KVM+NFS lane |
| `buf lint` and proto breaking check | `buf` is not installed in this environment | CI / proof gate |

These gaps mean the epic's §9 "3-node lane" and "5-node lane" rows remain
open. No timing, throughput, checksum-of-real-bytes, nested-lab, or hardware
claim is made by this file.

## Residual risks

1. **Node-attested digests.** As specified, the CP compares the two digests
   stord reports; it does not read the bytes itself (it has no mount). A
   compromised agent could lie about both digests. This is the same trust
   posture as live migration §9.10, not a stronger one.
2. **Committed-final recovery scope.** Missing-task recovery trusts the
   journaled `sha256:` digest and volume/temp/final naming shape plus the
   re-proved export fence. If a final was modified after rename, recovery
   refuses it rather than overwriting/deleting; an operator must reconcile.
   A CP swap refusal after stord commit leaves the committed final preserved
   and journaled with the source volume still authoritative at its old class.
3. **Temp cleanup after commit.** A completed row keeps its reported temp
   locator; the reaper calls `DestroyVolumeCopy` after the grace window. stord
   treats a missing temp as success and validates the basename, so this cannot
   unlink the committed final file. Checksum quarantines retain artifacts for
   inspection.
4. **Portable identity is not dataset lineage.** `export_ref` resolves by
   canonical `(server, export_path)` and deliberately ignores registry
   `mount_path` and per-node `fsid`; it does not prove the underlying export
   was not rebuilt, and an observed fsid is not treated as a cluster-wide
   dataset identity. Cross-host runtime proof remains unrun.
5. **Generation-scoped idempotency key** (see "Design refinements"). This is a
   deliberate, disclosed deviation from the epic's shorthand key so retries
   remain possible; it preserves the spec's one-live-copy guarantee.
6. **Legacy placement gate string codes.** The older E07
   `node_nfs_placement_rejection` surface still returns coded reason strings
   for put/create/legacy callers; E08 migration resolution uses the typed
   `ExportResolveError` mapping, while broader legacy-surface conversion was
   left out of this bounded port.
