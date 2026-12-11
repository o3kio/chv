# E08 — offline local→NFS volume migration

**Status:** unit/contract verification complete for the landed slice. The
3-node KVM + NFS-server lane and the 5-node capacity-contention lane required
by epic §9 were **not run** in this environment (see "Not run").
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
| Source | branch `feat/e08-volume-migration`, the commit landing this file |
| OS | Linux container host, one kernel |
| Rust | workspace `rust-toolchain.toml` pin |
| Database | SQLite in-memory through `run_migrations` (unit), plus the file-backed CP migration `0089_volume_migrations.sql` |
| NFS server | **none** — no real export was mounted for these tests |
| KVM | **none** — no nested-KVM hypervisor or guest was booted |
| CP + 3-node / 5-node | **not available** in this environment |

## What landed

| Layer | Change |
|---|---|
| stord (`chv-stord-core`) | `CopyVolume`, status, cancel, commit (`renameat2(RENAME_NOREPLACE)`), close, and reaper `DestroyVolumeCopy` over the temp-only `{mount}/{volume_id}.migr-{op8}.img` path. Already on the branch; **not** re-implemented here. |
| agent (`chv-agent-core`) | Carrier for start/status/cancel/commit/close and a new `DestroyVolumeMigration` relay to `StordClient::destroy_volume_copy`. The agent derives the temp/final locators from its own export configuration and refuses a wire locator (D-E08-10). |
| CP service | New `volume_migration` module: read-only preflight (§5.7 step 1), one `BEGIN IMMEDIATE` operation + journal row (step 2), destination `held` write lease (step 3), start/progress (step 4), digest compare (step 5), commit + single-transaction class/format/generation swap (step 6), rollback/terminalisation (step 7), attach/start guards (step 8), and a dedicated `VolumeCopyReaper` (step 9). |
| CP storage | `cmd/chv-controlplane/migrations/0089_volume_migrations.sql`: durable `volume_migrations` journal plus a partial unique index admitting only one non-terminal row per volume. |
| Proto / wire | `DestroyVolumeMigration` added to `control-plane-node.proto`; the existing E08 request/response messages are used unchanged. `chv-errors` now attaches the contract refusal code as gRPC response metadata (`chv-refusal-code`) and the CP recovers it, so a relayed `VOLUME_MIGRATION_*` refusal terminalises instead of being flattened to `Internal` and retried. |
| BFF | `POST /v1/volumes/migrate` and `POST /v1/volumes/migration-status`; `MutationService::{migrate_volume,volume_migration_status}` with a default `NOT_IMPLEMENTED` so unrelated test adapters keep compiling. The accept response is explicit that the operation is offline. |
| CLI | `chvctl volume migrate <volume_id> --to-class nfs [--expected-generation N] [--wait]` and `chvctl volume migration-status <volume_id>`. Without `--expected-generation` the migrate verb reads the current generation from `/v1/volumes/get` (the same rule-10 pattern as `volume delete`); `--wait` polls real bytes/phase, exits non-zero on a terminal failure, and fails rather than returning success if it never observes a terminal phase. |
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
2. **No CP locator.** The CP never mounts the export and never composes a
   path. It journals the absolute temp/final locators the agent reports only
   for reaping, and stord re-validates the temp basename and export identity.
3. **Source retained.** Commit changes the class/format/generation on the same
   `volume_id`; source bytes and the source locator are retained. Rollback
   after commit is an operator-driven reverse locator swap while detached, as
   specified in §5.7 step 7.
4. **Terminal phases.** A clean pre-commit rollback (cancel, capacity/export
   refusal, or stord's own `RolledBack`) journals the row `rolled_back`. A
   checksum quarantine, a post-commit-attempt failure, and the reaper's
   stale-row terminalisation stay `failed`; a rollback whose temp cleanup
   cannot be confirmed becomes `failed`/`VOLUME_MIGRATION_ROLLBACK_INCOMPLETE`.
   The operation is `Failed` in both cases because the intent did not succeed.

## Commands run

```bash
cargo fmt --all -- --check
cargo check -p chv-controlplane -p chv-controlplane-service -p chv-webui-bff -p chvctl -p chv-agent-core -p chv-stord-core -p chv-errors
cargo test -p chv-controlplane-service volume_migration
cargo test -p chv-controlplane-service with_timeout
cargo test -p chv-stord-core volume_copy
cargo test -p chv-agent-core e08_volume_copy_tests
cargo test -p chv-errors
```

All commands use the pinned toolchain from `rust-toolchain.toml`.

Broader regression runs on the branch (not just the E08 filters):

```text
cargo test -p chv-controlplane-service --lib   → 871 passed, 0 failed, 6 ignored
cargo test -p chv-webui-bff --lib              → 144 passed, 0 failed
cargo test -p chv-controlplane -p chvctl       → 58 passed, 0 failed
cargo clippy ... --all-targets -- -D warnings  → clean
```

## Proved by unit/contract tests

### CP accept / journal / lease / guards

| Test | Proves |
|---|---|
| `chv-controlplane-service::volume_migration::tests::accept_journals_one_operation_and_row_and_holds_the_lease` | Steps 1–3: one `MigrateVolume` operation and one journal row, accepted status, export identity journaled, positive lease epoch; same-generation replay converges; a changed generation is `StaleGeneration`. |
| `...::accept_refuses_an_attached_source_with_the_contract_code` | D-E08-2: a stopped-but-attached volume is `VOLUME_MIGRATION_SOURCE_BUSY`, and no journal row is left behind. |
| `...::accept_refuses_non_raw_and_non_local_sources` | Non-raw and non-local sources are `VOLUME_MIGRATION_UNSUPPORTED`. |
| `...::accept_refuses_capacity_shortfall_on_the_fully_allocated_size` | §5.7.1: capacity + headroom must fit the fresh export; a sparse-friendly logical size is not enough. |
| `...::second_accept_while_active_is_in_progress` | The partial unique index refuses a second non-terminal journal row for the same volume. |
| `...::attach_and_start_guards_see_the_active_row` | Step 8: attach is refused while a copy is live; a VM with a mid-copy volume is refused a start. |
| `...::status_json_reports_real_progress_and_terminal_state` | The BFF/CLI status shape reports real bytes, percent, terminal flag, and the reported temp locator. |

### Reaper / fail-closed

| Test | Proves |
|---|---|
| `...::sweep_fail_closes_a_stalled_row_releases_the_lease_and_fails_the_operation` | Step 9: a row untouched past the stall timeout is terminalised `failed`, its operation becomes `Failed` with `VOLUME_MIGRATION_NOT_READY`, and the pre-commit lease is released so a retry is not blocked for its TTL. |

### BFF surface

| Test | Proves |
|---|---|
| `chv-controlplane-service::bff_mutations::tests::volume_migration_errors_map_to_the_documented_http_statuses` | The accept/status closure maps `Precondition`/`LeaseRefused`/`StaleGeneration`/capacity to 409 with the contract code, `Unimplemented` to 501, missing to 404, and malformed input to 400. |

### Commit swap / replay

| Test | Proves |
|---|---|
| `...::commit_swap_switches_class_and_bumps_the_generation_exactly_once` | Step 6: one transaction moves `local`→`nfs`, forces `raw`/`migratable`, bumps the generation once, and journals the final locator; a crash replay does not bump a second time. |
| `...::commit_swap_refuses_a_volume_that_is_neither_local_nor_nfs` | A concurrent class change is `VOLUME_MIGRATION_ROLLBACK_INCOMPLETE` and leaves the third party's class intact. |
| `...::terminal_phase_distinguishes_clean_rollback_from_incomplete_or_failed` | Step 7: a clean pre-commit rollback is journaled `rolled_back`, an incomplete rollback is `failed`/`ROLLBACK_INCOMPLETE`, and an ordinary failure stays `failed`. |

### stord copy/verify/commit/rollback (existing branch work)

| Test | Proves |
|---|---|
| `chv-stord-core::volume_copy::tests::happy_path_copies_raw_and_reports_equal_digests` | Copy + verification happy path. |
| `...::equal_size_different_bytes_yield_different_cp_visible_digests` | Equal size is not evidence; the CP-visible digests differ. |
| `...::digest_mismatch_marks_failed_and_quarantines_the_temp` | A mismatch is terminal and never renamed. |
| `...::commit_renames_the_verified_temp_and_replays_idempotently` | Commit is an atomic no-replace rename and replay-safe. |
| `...::commit_before_verification_is_refused` | No unverified rename. |
| `...::commit_never_overwrites_an_unrelated_final_file` | No data loss at the final path. |
| `...::cancel_before_completion_reports_rolled_back_and_keeps_the_temp` | Rollback leaves the temp for the reaper. |
| `...::destroy_copy_temp_reclaims_only_a_valid_temp` | Reaper deletes only `{volume_id}.migr-{8hex}.img`; a live copy is refused. |
| `...::rename_noreplace_never_replaces_an_existing_final` | The no-replace primitive itself. |
| `...::destination_outside_the_export_is_refused`, `...::existing_temp_is_refused_with_already_exists` | Path/export fences. |
| `...::same_copy_id_replays_the_existing_status`, `...::a_second_copy_id_for_a_live_volume_is_refused_as_busy` | Restart-safe replay and one-writer fencing. |

### Agent carrier

| Test | Proves |
|---|---|
| `chv-agent-core::...::derives_the_temp_and_source_locators_from_the_export_identity` | The agent, not the CP, derives `{mount}/{volume_id}.migr-{op8}.img` and the source locator. |
| `...::the_temp_tag_is_deterministic_for_one_operation` | Replayed dispatch converges on the same temp. |
| `...::refuses_an_unpermitted_target_or_source_class` | Only local raw → nfs is accepted. |
| `...::refuses_a_copy_without_the_export_identity_or_a_lease` | Missing identity/lease fails before stord. |
| `...::phase_names_are_stable_for_the_journal` | Status phase strings are stable for CP state transitions. |

### Error transport

| Test | Proves |
|---|---|
| `chv-errors::...` refusal-code metadata test | A `ChvError::Precondition` keeps its contract code on the gRPC status metadata, so the CP does not string-match or retry a deterministic refusal. |
| `chv-controlplane-service::node_client::tests::with_timeout_recovers_the_relayed_contract_refusal_code` | The CP recovers that code from a relayed `FAILED_PRECONDITION` status and returns a typed `ChvError::Precondition`. |

## Not run (and who owns it)

| Lane | Why not run | Owner |
|---|---|---|
| 3-node nested-KVM copy + re-attach on a second node over a real NFS export | No hypervisor/KVM or NFS server in this environment | E08 integration lane / E13 qualification |
| 5-node concurrent copies under export capacity pressure | Same | E08 / E13 |
| Kill-the-process-mid-copy integration against a real CP+agent+stord composition | No multi-process cluster running here | E08 integration lane |
| Measured copy timing and real checksums against a real volume | No real datapath | E08 evidence refresh on the KVM+NFS lane |

These gaps mean the epic's §9 "3-node lane" and "5-node lane" rows remain
open. No timing, throughput, checksum-of-real-bytes, or hardware claim is made
by this file.

## Residual risks

1. **Node-attested digests.** As specified, the CP compares the two digests
   stord reports; it does not read the bytes itself (it has no mount). A
   compromised agent could lie about both digests. This is the same trust
   posture as live migration §9.10, not a stronger one.
2. **Crash between rename and class swap.** The copy session stays open and
   the volume stays `local` while the verified final file exists on the
   export. The next tick replays commit + the swap; if the CP is down past the
   stall timeout, the reaper marks the operation `VOLUME_MIGRATION_NOT_READY`
   and the operator must reconcile. The source is untouched throughout.
3. **Temp cleanup after commit.** A completed row keeps its reported temp
   locator; the reaper calls `DestroyVolumeCopy` after the grace window. stord
   treats a missing temp as success and validates the basename, so this cannot
   unlink the committed final file.
4. **Generation-scoped idempotency key** (see "Design refinements"). This is a
   deliberate, disclosed deviation from the epic's shorthand key so retries
   remain possible; it preserves the spec's one-live-copy guarantee.
