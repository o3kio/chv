# E02 — node lifecycle completion

**Status:** local unit/integration verification complete; the 3-node KVM lane
was not run in this environment (see “Not run”). **No capability claim:** this
evidence does not qualify the cluster for production; E13 owns the qualification
pack.
**Program:** `cluster-1.0`
**Epic:** [E02](../../plans/epics/cluster-1.0/E02-node-lifecycle.md)
**Plan:** [`2026-12-09-e02-node-lifecycle-plan.md`](../../plans/2026-12-09-e02-node-lifecycle-plan.md)
**Base:** `b7b06b2c` plus this working tree on `feat/e02-node-lifecycle`

## Environment

| Field | Value |
|---|---|
| Source | this worktree, branch `feat/e02-node-lifecycle` |
| OS | Linux (container host, one kernel) |
| Rust | workspace `rust-toolchain.toml` pin |
| Target dir | `CARGO_TARGET_DIR=/root/git/chv/target` |
| CP + 3-node / 5-node KVM | not available in this environment |
| BMC/PDU | not available (E12) |

## 1. What shipped

| Surface | Change |
|---|---|
| Store | `0074_node_lifecycle_removal.sql` adds `removed_at`, `removed_by`, `removed_reason`, `membership_state`; node tombstone transaction; late-report refusal; workload selection; placement exclusion |
| Service | typed `ClusterApi` errors; drain/maintenance/exit/resume guards; synchronous remove with graceful → forced stop-and-confirm; certificate revocation in the tombstone transaction; `RemoveNode` gRPC |
| BFF | mutate options (`allow_workload_stop`, `force`, `reason`), admin-only removal, typed 409/404 bodies, removed-node exclusion from list/get/health/totals/console/imports |
| CLI | `node drain --allow-workload-stop`, `node maintenance --force --reason`, `node pause`, `node resume`, `node remove --allow-workload-stop --reason` |
| WebUI | node detail pause/resume/drain/maintenance/remove actions with a confirmation dialog (typed node id + workload stop + reason; admin-only remove) |

## 2. Removal model and safety argument

Removal is **synchronous, operator-initiated, and idempotent**; E02 adds no
background reaper and no live migration.

1. Unknown node → `NODE_NOT_FOUND`. Already-tombstoned node → idempotent OK
   with no second revocation/operation rewrite.
2. Reachability is derived from the D-CL3 heartbeat (`> 30 s` or explicit
   `Unreachable` overlay = unreachable).
3. `NODE_REMOVAL_UNSAFE` refuses:
   - any may-run workload without `allow_workload_stop`;
   - **every** unreachable node, whether or not VMs are currently recorded:
     until E12 there is no confirmed hard power-off, and certificate
     revocation is not a data-plane fence.
4. With `allow_workload_stop` on a reachable node, one durable `StopVm` intent
   per may-run VM is journaled. After the graceful window (`timeout / 2`,
   default 30 s) every VM not observed `Stopped` gets a `ForceStopVm`
   (`force=true`). Polling continues until the total bounded wait (default
   60 s) expires.
5. Timeout/refusal marks the `RemoveNode` operation `Failed` with
   `NODE_REMOVAL_UNSAFE` and leaves the stop intents durable; the operator
   retries.
6. On confirmed `Stopped`, one `BEGIN IMMEDIATE` transaction:
   - refuses (`NODE_REMOVAL_UNSAFE`) while any non-stop operation for the node
     or its VMs is still `Running`, because that work may already be on the
     wire;
   - fails every remaining queued node/VM operation with `NODE_REMOVED` (this
     includes a stop intent, since the VM is confirmed stopped);
   - stamps the tombstone, clears `agent_ws_address`, sets
     `membership_state='removed'`;
   - revokes the recorded certificate serial (reason
     `node removed: <operator reason>`, `revoked_by` = actor), skipping `NULL`;
   - marks the removal operation `Succeeded`.
7. Operation admission cannot race the tombstone: the INSERT that journals a
   non-cleanup operation carries an `EXISTS (nodes.removed_at IS NULL)` guard
   inside the same SQL statement, and acceptance/retry writes are
   status-guarded so `Failed/NODE_REMOVED` is never resurrected. The
   orchestrator claim query excludes operations resolved to a tombstone,
   dispatch and network-policy fanout re-check it, and BFF direct-insert paths
   (resize, volume create/delete, import, network policy update) run under
   `BEGIN IMMEDIATE` with the same guard. The BFF tombstone checks resolve a
   VM's node with the same target-first precedence as the dispatch claim
   (`COALESCE(target_node_id, vms.node_id)`), so diverged placement columns
   cannot admit work for a node the orchestrator will never claim. Removal
   fails queued operations and refuses while a non-stop operation is running
   for the node's VMs, volumes, and node-scoped networks.
8. Removal is repeated-idempotent and returns the operation that actually
   removed the node (never a synthetic id); `upsert_node` returns `Conflict`
   and `ensure_node_record` returns `NotFound` for a tombstone, so a removed id
   is never resurrected; re-enrollment requires a new `node_id`.
9. VMs retained on a removed node stay cleanable: `start`/`reboot` are
   `NODE_NOT_FOUND`, but an authorized `stop`/`delete` completes in the control
   plane (desired state, volume detach, observed tombstone) without dispatching
   to the removed host. The BFF `/v1/vms/delete` route delegates the same
   tombstone case to the lifecycle cleanup path instead of inserting an
   `Accepted DeleteVm` that can never dispatch. Cleanup reads the tombstone
   after journaling and, if removal commits before acceptance, supersedes only
   the exact `Failed/NODE_REMOVED` outcome with the control-plane completion
   (never any other terminal state). Cleanup admission always persists the
   stop/delete intent; a failed write records `INTENT_PERSISTENCE_FAILED`
   without overwriting `NODE_REMOVED`, and a retry may supersede only that
   exact failure (or the removal result) once persistence succeeds.

The safety bet is conservative: `workload_may_run` treats missing desired or
observed evidence as “may run”, and confirmed stop requires an actual observed
`Stopped`. A wrong/stale observation therefore delays removal rather than
silently orphaning a running VM.

Injected wait for tests:
`LifecycleServiceImplementation::with_removal_wait(timeout, poll_interval)`.

## 3. High-risk disclosure

This change touches high-risk lifecycle authority and data-loss-adjacent
surfaces:

- **Lifecycle authority:** the control plane, not the agent, now owns node
  identity removal; the agent implements `remove_node` as `UNIMPLEMENTED`.
- **Idempotency/crash recovery:** every stop intent is durable before polling;
  the tombstone is a single `BEGIN IMMEDIATE` transaction; retry is an
  idempotent success. A crash after stop intents but before tombstone leaves the
  node live with durable stop intents, which is fail-safe.
- **DB migration:** `0074` is additive (`ALTER TABLE ADD COLUMN` + index); no
  destructive rewrite.
- **Destructive node removal:** admin-only at the BFF/CLI, guarded by typed
  confirmation (node id + reason) in the WebUI.
- **Stop-and-confirm safety:** removal cannot complete while a workload may run
  without opt-in, while the node is unreachable, or while a non-stop operation
  is in flight. Certificate revocation is hygiene, never the fence.
- **Deferred:** `volume_leases` release is E07 (no table exists yet, so no lease
  can leak in this release); BMC/PDU fencing is E12; D-CL4 quorum gating for
  removal is E12 (E02 refuses unsafe removals, it does not implement a quorum).

## 4. Commands and results

All commands run from `/tmp/opencode/chv-e02` with
`CARGO_TARGET_DIR=/root/git/chv/target`, except the UI command.

| Command | Result |
|---|---|
| `cargo fmt --all --check` | clean (`FMT_OK`) |
| `cargo check -p chv-controlplane-store -p chv-controlplane-service -p chv-webui-bff -p chvctl` | passed |
| `cargo test -p chv-controlplane-store` | 226 passed, 0 failed |
| `cargo test -p chv-controlplane-service` | 681 passed, 0 failed, 6 ignored |
| `cargo test -p chv-webui-bff` | 144 unit + all integration suites passed, 0 failed |
| `cargo test -p chvctl` | 27 unit + 56 contract passed, 0 failed |
| `cargo nextest run --workspace --no-fail-fast` | 3516 passed, 13 failed, 26 skipped; all 13 failures are the pre-existing `chv-agent-runtime-ch` `UnsafePath` fixture failures, workspace compiled cleanly |
| `cargo clippy --workspace -- -D warnings` | passed |
| `cargo test --workspace --doc` | passed |
| `cd ui && npm install && npm run build` | passed |
| `cd ui && npm run check` | 0 errors, 0 warnings |

One earlier combined test run hit a pre-existing free-space race in
`monitoring_ingest_tests::disk_full_degrades_monitoring_but_not_lifecycle`
(the fixture adds 64 MiB to the live free-space reading, and another process
released space between the fixture probe and the service probe). The isolated
rerun and the final full run both passed (`677 passed; 0 failed; 6 ignored`).
This is unrelated to E02; no E02 test failed in any run.

Focused tests that carry the contract:

| Test | Proves |
|---|---|
| `tombstone_node_is_durable_idempotent_and_refuses_resurrection` | durable tombstone, revocation row, idempotent retry returning the recorded operation, concurrent loser failed `NODE_REMOVED`, `upsert`/`ensure` refusal, `node_exists`/serial reads exclude tombstones |
| `tombstone_node_without_certificate_serial_skips_revocation` | `NULL` serial is a no-op, not an error |
| `list_node_workloads_reports_desired_and_observed_placements` | desired, observed, and historical placement are visible to removal |
| `removed_node_is_not_a_placement_target` | placement never returns a tombstone |
| `test_drain_blocks_running_workloads_without_opt_in_and_stops_with_it` | `DRAIN_BLOCKED` then durable `StopVm` on opt-in |
| `test_enter_maintenance_guards_running_workloads_and_requires_force_reason` | guard, force reason, membership `maintenance` |
| `test_exit_maintenance_requires_fresh_evidence` | stale heartbeat/inventory → `NODE_NOT_SCHEDULABLE` |
| `test_resume_scheduling_rejects_non_tenant_ready_lifecycle` | resume guard |
| `test_remove_node_refuses_unsafe_running_and_unreachable_workloads`, `test_remove_node_refuses_an_unreachable_node_even_without_workloads` | no tombstone on refusal, including an empty unreachable node |
| `test_remove_node_tombstones_after_observed_stop_and_revokes_certificate` | confirmed stop then tombstone + revocation, idempotent retry |
| `test_remove_node_pins_a_desired_running_workload_that_is_currently_stopped` | desired-Running/observed-Stopped is may-run: removal journals `StopVm` before tombstones |
| `tombstone_node_refuses_while_a_non_stop_operation_is_in_flight`, `tombstone_node_reconciles_volume_and_network_operations`, `operation_admission_and_acceptance_are_tombstone_safe` | in-flight VM/volume/network work blocks the tombstone; queued volume/network operations fail `NODE_REMOVED`; admission and acceptance cannot race it or resurrect `NODE_REMOVED`; only the exact removal outcome may be superseded by a control-plane cleanup |
| `test_drain_retries_reconcile_missing_stop_intents_and_return_the_recorded_op` | a retry on an already-Draining node re-journals a missing stop and returns the recorded operation |
| `test_membership_state_preserves_maintenance_and_pause_independently` | pause does not erase `maintenance`; exit leaves the independent pause as `cordoned` |
| `node_lifecycle_ages_use_ceiling_for_strict_d_cl3_boundaries` | 15.4 s/45.4 s report 16/46, so strict `>` boundaries are not rounded down |
| `test_removed_node_refuses_start_but_allows_cleanup_stop_and_delete` | start refused; stop/delete cleanup terminalizes without an agent |
| `vm_delete_on_a_removed_node_routes_to_lifecycle_cleanup` | the BFF delete route does not insert a direct dispatchable `DeleteVm` for a tombstone |
| `vm_delete_checks_the_dispatch_target_not_the_recorded_placement`, `resize_checks_the_dispatch_target_not_the_recorded_placement` | BFF cleanup/resize use the same target-first node precedence as dispatch when `vms.node_id` and `vm_desired_state.target_node_id` diverge |
| `rejects_a_removed_node_with_404_and_zero_journaling`, `resize_on_a_removed_node_is_refused_and_journals_nothing` | BFF volume-create and VM-resize direct inserts guard the tombstone and journal nothing on refusal |
| `delete_on_a_removed_node_journals_a_succeeded_control_plane_operation` | a volume delete on a tombstoned node is born `Succeeded` instead of stranding an `Accepted` task |
| `update_on_a_network_anchored_to_a_removed_node_is_refused` | a node-scoped network update refuses without bumping its generation or journaling an unclaimable policy task |
| `cleanup_admission_persists_intent_when_removal_won_the_race` | cleanup admission still writes `Stopped` when removal terminalized the operation before admission |
| `cleanup_persistence_failure_never_destroys_the_removal_outcome_and_stays_retryable` | a failed intent write preserves `NODE_REMOVED`, records `INTENT_PERSISTENCE_FAILED`, and a retried stop reaches `Succeeded` |
| `test_remove_node_escalates_to_force_stop_then_times_out_unsafe` | graceful `StopVm` → `ForceStopVm` → `NODE_REMOVAL_UNSAFE`, no tombstone |
| `test_removed_node_late_report_is_refused` | late state report is `NotFound` and does not update observation |
| `removed_node_is_hidden_from_health_surfaces`, `removed_node_is_absent_from_list_and_get` | BFF reads exclude tombstones |
| `removed_node_console_url_is_typed_unavailable` | a tombstone console request is a typed `CONSOLE_ROUTE_UNAVAILABLE` 503, never a URL |
| `node_remove_rejects_operator_with_403` | removal is admin-only at the route |
| `node_drain_row`, `node_maintenance_enter_row`, `node_pause_and_resume_rows`, `node_remove_row` | CLI forwards the new actions and options (`allow_workload_stop`, `force`, `reason`) |

## 5. Not run

| Lane | Why |
|---|---|
| 3-node explicit placement → drain → remove | no nested KVM/multi-host lab here |
| 5-node concurrent drains + CP restart mid-drain | same |
| Real BMC/PDU fence path | E12; no hardware |
| A clean workspace nextest | the 13 pre-existing `chv-agent-runtime-ch` `UnsafePath` failures remain; every other workspace package is green |

## 6. Explicit deferrals

- **E07 volume leases:** no `volume_leases` table exists; removal records the
  dependency but releases no lease. E07 must wire release into the same
  transaction.
- **E12 fencing:** every unreachable node is refused, never fenced by
  revocation. A confirmed power-off is the E12 unblock criterion.
- **E12 / D-CL4 quorum:** removal is not quorum-gated in E02; a single active
  control plane (ADR-011) is the authority until E12.
- **E09 live migration/evacuation:** drain blocks or stops, it never migrates
  off.
- **E01 transport:** the work stays on the existing Unix-socket dispatch.
