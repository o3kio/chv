# E09 — shared-storage live migration (lab lane)

**Status:** E09-lab verified end to end on a two-node nested-KVM lab over a real
NFSv4.2 export and a dedicated WireGuard migration tunnel. `E09-qual` (3- and
5-node lanes, 100-migration runs, blackout SLO, split-VM injection at scale) was
**not run** in this environment (see “Not run”).
**Program:** `cluster-1.0`
**Epic:** [E09](../../plans/epics/cluster-1.0/E09-live-migration.md) (§9.1 lane split)
**Contract:** [`chv-live-migration-v1`](../../specs/contracts/chv-live-migration-v1.md)
**ADRs:** [ADR-033](../../specs/adr/033-live-migration-shared-storage.md),
ADR-029 (multi-host dispatch), ADR-031 (interim `nfs` substrate)
**Capability claim:** none. This lane proves the shared-storage state machine,
the `handoff_prepared` → pause → `activate(E+1)` handoff, standby creation with
`direct=true`/`memory.shared=true`, the destination-side completion verdict, and
the no-source-resume rule on a two-node lab. It claims **no** multi-host
qualification and **no** blackout SLO.

## Environment

| Field | Value |
|---|---|
| Code under test | `feat/e09-lab` at `58a8dd63` (the lab-proven batch) plus the three review-fix batches. The final batch adds post-cutover forward recovery, the orphan-ticket sweep, the synchronous admission gate (`FAILED_PRECONDITION`/409), destination export identity, unattributed/stale Running rejection, in-flight anti-affinity reservation, deterministic-refusal retry policy, and reaper pre-send cleanup; the third batch closes the reaper-vs-send, activation-provenance, orphan-release, and replay-before-freshness races (§3.3). Everything after `58a8dd63` is covered by the unit/integration gates below; it was **not** re-run on the lab (it changes no phase semantics). |
| CP binary under test | sha256 `d0fac82e…` (built from the pre-commit working tree of `58a8dd63`) |
| agent binary (both nodes) | sha256 `95acea45…` |
| Cloud Hypervisor (both nodes) | stock `v53.0`, sha256 `448af3d4…` |
| Topology | CP host `192.168.122.1`; two nested-KVM hypervisor VMs `chv-a` `192.168.122.11`, `chv-b` `192.168.122.12` |
| Shared export | host `/srv/chv-shared` → both nodes `/mnt/chv-shared` (NFSv4.2) |
| Migration network | `wg0`; CP `[migration] network_cidr = 10.77.0.0/24`; `chv-a` advertises `10.77.0.1`, `chv-b` `10.77.0.2`; receiver `tcp://10.77.0.1:49152`, port range `49152..=49200` |
| Guest | `e09-mig-1`, `10.90.0.18`, 2 GiB, one raw `nfs`-class migratable volume (`ed6afc23…`), `direct=true`, `memory.shared=true` |
| authority mode | `legacy` on both agents; the core-managed `migrate_vm` path is not exercised here |
| CP database | file-backed SQLite; schema head `0086` at proof time. `0087_migration_ticket_owner.sql` landed with the review fixes and is covered by store/service tests, not by a lab re-run. |

## 1. Scenario and result

Request through the product surface (BFF → CP → both agents → Cloud Hypervisor):

```json
{"vm_id":"54abf27f7e6f877e56cca1f76efd99a2","action":"migrate",
 "target_node_id":"chv-a","mode":"shared_storage_memory"}
```

```json
{"accepted":true,"summary":"migrate vm accepted",
 "task_id":"MigrateVm-0698a5396bf806231f6341be9154c67a",
 "vm_id":"54abf27f7e6f877e56cca1f76efd99a2"}
```

The guest resumed on the destination as **the same guest**:

| Property | Before (source `chv-b`) | After (destination `chv-a`) |
|---|---|---|
| guest boot id | `1d2474a0-497d-4563-bf6d-8603a54a3eb3` | identical |
| guest uptime | 170 s | 287 s |
| canary in guest memory | `SHM_CANARY=1796972041` | identical |
| guest heartbeat | advancing | advancing |
| migration phase | — | `Completed` |
| lease witness | `chv-b`, epoch 6, `held` | `chv-a`, epoch 7, `held` |
| node / VM health | both nodes `Healthy` | VM `Running`/`Healthy` on `chv-a` |

The source-side guest check after cutover is `No route to host` from `chv-b`;
the guest is no longer reachable there. The same guest was then read through the
destination, which is where the boot id, uptime, canary and heartbeat above come
from.

### 1.1 Cutover ordering (CP and agent logs)

| Time (UTC) | Actor | Event |
|---|---|---|
| 06:54:11.300 | CP | shared migration started, `source=chv-b dest=chv-a` |
| 06:54:11.306 | CP | handoff tickets committed; source keeps write authority until cutover; `dest_address=10.77.0.1` |
| 06:54:13.458 | CP | destination standby VMM present (`ping_vmm` `alive=true`) |
| 06:54:13.533 | CP | destination receiver listening on `tcp://10.77.0.1:49152` |
| 06:54:13.589 | source agent | `migrate_vm` acked; disk+memory task spawned, `volume_count=0` (shared storage) |
| 06:54:13.591 | source agent | `send-migration` dispatched |
| 06:55:37.722 | dest agent | reconcile still refuses to auto-start the prepared standby |
| 06:55:41.251 | dest agent | post-migration serial console re-attached; receive completed, VM running |
| 06:55:41.953 | source agent | completion probe: VMM exited (`receiving on a closed channel`), as designed |
| 06:55:42.157 | source agent | send reported successful; volume hints marked `handed_off` |
| 06:55:43.658 | CP | handoff ticket **activated** at the destination, epoch 7 |
| 06:55:47.670 | dest agent | prepared ticket promoted to a write grant (`epoch=7`, `live_opens=1`) |
| 06:55:49.664 | CP | migration `Completed` |

The 6 s between guest resume (06:55:41) and promotion (06:55:47) is the designed
path: the standby opens the volume **without** a `VolumeLeaseGrant`; the
destination's reconcile tick performs the first post-activation acquire at `E+1`,
which promotes the ticket. Epoch numbers were never reused across the session
(2, 3, 4, 5, 6, 7).

## 2. Preflight refusal matrix

Refusals are `FAILED_PRECONDITION` (HTTP 409) carrying the contract §5.1 code as
the first token, and the operation row records that code. Proved by:

| Refusal | Test |
|---|---|
| `MIGRATION_MEMORY_NOT_SHARED` | `migration_shared::tests::shared_preflight_refuses_non_shared_memory` |
| `MIGRATION_UNSUPPORTED_LOCAL_STORAGE` / `MIGRATION_UNSUPPORTED_QCOW2` | `shared_preflight_refuses_local_storage_and_qcow2` |
| `MIGRATION_VM_UNHEALTHY` (never observed / not Running / snapshot in flight) | `shared_preflight_refuses_an_unobserved_or_not_running_vm`, `shared_preflight_refuses_an_attached_volume_with_a_snapshot_in_progress` |
| `MIGRATION_DEST_UNREACHABLE` (missing/stale heartbeat, missing/stale inventory) | `shared_preflight_refuses_a_stale_or_missing_destination_endpoint` |
| `MIGRATION_UNSUPPORTED_NAT` / `MIGRATION_UNSUPPORTED_NETWORK` | `shared_preflight_refuses_nat_and_overlay_nics` |
| `MIGRATION_NETWORK_UNISOLATED` (no `network_cidr`, address outside it, stale/absent advertisement, management address reused) | `shared_preflight_requires_a_declared_migration_network`, `shared_preflight_refuses_an_address_outside_the_cidr`, `shared_preflight_refuses_a_management_address_as_the_migration_address`, `receiver_url_must_match_the_approved_migration_endpoint` |
| source-placement mismatch | `shared_preflight_refuses_a_vm_not_placed_on_the_requested_source` |
| `MIGRATION_IN_PROGRESS` (store-enforced, one non-terminal row per VM) | `migration_shared::tests::one_non_terminal_migration_per_vm_is_store_enforced` |
| `MIGRATION_PAUSE_FIRST_UNSUPPORTED` | `tests::test_lifecycle_migrate_vm_rejects_shared_mode_with_pause_first`, `bff_mutations::tests::migrate_vm_with_shared_mode_refuses_pause_first_true` |
| `MIGRATION_LEASE_CONFLICT` (ticket held / not commit-able at `E+1`) | `handoff_tickets_are_committed_once_and_released_on_abandonment`, `volume_lease::tests::prepared_tickets_name_their_operation_and_only_that_operation_releases_them` |
| `MIGRATION_ANTI_AFFINITY` (a same-group member already runs on the destination, or is already migrating there) | `preflight_refuses_an_anti_affinity_violation_on_the_destination`, `preflight_refuses_an_anti_affinity_member_already_migrating_here` |
| `MIGRATION_DEST_PATH_MISMATCH` (destination absolute path, export source, or fsid differs) | `shared_preflight_refuses_a_different_destination_export` |
| `MIGRATION_VOLUME_READ_ONLY` (a migratable volume is read-only) | `shared_preflight_refuses_local_storage_and_qcow2` |
| `MIGRATION_VM_UNHEALTHY` with an unattributed or stale (>45 s) Running report | `shared_preflight_refuses_unattributed_or_stale_running_reports` |
| deterministic refusal is terminal for retry (no `RestartPreSend`) | `migration_retry_disposition_separates_pre_send_from_post_send` |
| synchronous admission: refused shared request returns 409 and journals nothing | `tests::test_lifecycle_migrate_vm_refuses_shared_preflight_synchronously` |
| code → 409 mapping (`ChvError::Precondition` / `FAILED_PRECONDITION`) | `refusal_prefixes_the_contract_code_and_is_a_409_precondition`, `chv-errors::tests::precondition_preserves_the_contract_code_and_maps_to_failed_precondition` |

Checks that are **not** implemented at preflight and are deferred to E09-qual:
destination vCPU/memory headroom (`MIGRATION_DEST_CAPACITY`), CPU baseline
compatibility (`MIGRATION_CPU_INCOMPATIBLE`), destination `direct=true`/tap
pre-creation feasibility beyond the CP-wide network identity check, and
`MIGRATION_SEED_LOCAL` (needs the seed/cloud-init device model).

Three of these deserve the rationale rather than a bare "deferred":

- **`MIGRATION_DISK_BUFFERED_IO` is inherently agent-side.** The CP chooses
  `direct=Some(true)` for `nfs`+migratable disks; whether the open actually
  used `O_DIRECT` is only observable where the file is opened. The source agent
  asserts it against the *applied* disk spec before entering the send path. A
  refusal therefore happens after `send_invoked_at` only if the agent
  contradicts the CP's own spec, which is a protocol fault, and it resolves to
  `NeedsAttention` — contract-legal, never a rollback.
- **`MIGRATION_SEED_LOCAL` has no separate device in v1.** Every attached disk
  must be `nfs`-class or the migration is refused
  `MIGRATION_UNSUPPORTED_LOCAL_STORAGE`; a file-backed device that is not a
  volume row makes the destination standby create fail **before** the send,
  which rolls back. A first-class seed-device check lands with the seed model.
- **Capacity/CPU checks need destination inventory fields the arena lane does
  not yet model.** The destination must report fresh inventory before
  preflight; adding the fields without a 3/5-node lane would be unqualified
  code, so they stay `E09-qual`.


## 3. Failure injection — what the lane actually exercised

Twelve product-surface attempts were made; eleven failed and each produced a
durable, terminal CP row. They are the split-VM prevention evidence:

| Observation | Class | Fix in this lane |
|---|---|---|
| Source reported success while the destination receiver had never bound (`failed to lookup`) and the CP booked `Completed` | **false success** | destination reports `Completed`/failure; the CP holds a source-only post-send failure and never maps it to success |
| A stale destination standby from the previous attempt was treated as a live VM conflict (a successful `ping_vmm` RPC was read as `alive`) | refusal correctness | check 15 requires `ping_vmm.alive == true` |
| Standby spec inherited `serial.sock`, so the incoming config could not bind consoles and aborted at Config | standby contract | standby uses `serial_mode=Off`; the receiver re-attaches the Socket device after resume |
| Destination restore failed opening the restored tap with `EPERM` (stock CH has no `CAP_NET_ADMIN`) | lab deviation (§4) | lab-only file capability; E09-qual successor required |
| A cancel tombstone recorded for a previous attempt was honoured by the retry's stable `operation_id` | stale tombstone | tombstones are scoped to the dispatch instant that recorded them |
| Source post-send probe lost the exited VMM's channel and reported `Failed` after a physically successful cutover | in-doubt verdict | the CP keeps a post-send source failure non-terminal (`CHV_MIGRATION_PROGRESS_DROPPED_TOTAL`) and lets the destination verdict / `wait_for_cutover` decide |
| No source resume after `send-migration` (every post-send failure ended `NeedsAttention`) | D-CL2 point of no return | `migration_retry_disposition` separates pre-send (`RestartPreSend`) from post-send (`Terminal`); `NeedsAttention` is never auto-rolled-back |
| A definitive destination receive failure left the aborted standby definition alive, so every retry was refused `MIGRATION_DEST_CONFLICT` | cleanup | delete the aborted standby on a definitive failure only (unknown/timeout deliberately excluded) |
| After an agent restart, `adopt_running_vms` rebuilt only the adapter process map, so reconcile deleted/re-created the adopted VM every tick | restart recovery | seed runtime records from CH `vm.info` + the desired fragment |
| Destination reconcile reported the prepared standby as degraded on every tick | observability | expected `NFS_LEASE_HELD` on a prepared standby is skipped via the prepared/handed-off hints |

Ordering proof for the review-fix batch (unit): a durable `migration_intent` is
written immediately before `send_migration`
(`migration::tests::source_send_persists_the_migration_intent_before_dispatch`),
an unpersistable intent refuses the send and resumes the paused source
(`source_send_refuses_when_the_intent_cannot_be_persisted`), a definitive send
failure clears the intent again because the source is resumed as the writer
(`definitive_send_failure_clears_the_persisted_intent`) while an unknown outcome
keeps it (`unknown_send_outcome_keeps_the_persisted_intent`), reconcile refuses
to start/restart a VM with an unresolved intent
(`reconcile::tests::unresolved_migration_intent_blocks_automatic_start`), a node
explicitly chosen as destination clears a stale source intent but refuses while
its own source task is still registered
(`agent_server::tests::migrate_vm_destination_refuses_a_guest_still_sending_here`),
and a replayed send marker fails closed
(`migrations::tests::mark_send_invoked_separates_fresh_from_replay_and_terminal`).

### 3.1 Operator override after `NeedsAttention`

`NeedsAttention` is an incident state, and the runbook is "inspect first". An
explicit `StartVm`/`RebootVm` is *not* refused by the agent the way the
automatic reconcile path is: that would leave a paused source with no recovery
except deleting the VM, and there is no "the source is the writer" override in
v1. Two things bound the risk. The lease, not the intent, is the authority
(D-CL1). If the CP already activated `E+1` at the destination, a resumed
source's renewal at `E` is answered `Stale` and the E07 pause → stop ladder
fences it within one renewal interval. If the CP did **not** activate (the
`MIGRATION_CUTOVER_UNKNOWN`/`MIGRATION_ACTIVATION_FAILED` case), the source is
still the sole owner of `E` and resuming it is the correct recovery — the
destination never ran. The durable intent keeps the *automatic* path closed
indefinitely either way, so a source agent restart never resurrects the guest
on its own. Operator-visible recovery is deleting the source definition (the
disk is untouched; §4 rule 10) or migrating the guest back to this node, which
clears the intent as a destination dispatch.

### 3.2 Post-cutover recovery and cleanup

D-CL2 rule 7 is implemented forward, not as an operator prompt. Startup
reconciliation attempts activation and placement completion for a shared row
left in `Cutover`/`Activating`, and only records `NeedsAttention` when a
durable check refuses:

| Behaviour | Test |
|---|---|
| forward recovery activates, waits for destination promotion, completes placement, and marks the operation `Succeeded` | `migration_shared::tests::forward_recovery_completes_a_post_cutover_shared_migration` |
| no live ticket → refusal, row untouched, caller records `NeedsAttention` with the code | `migration_shared::tests::forward_recovery_refuses_without_a_live_ticket` |
| restart wiring: forward attempt precedes the NeedsAttention fallback and the reason records both | `migration::tests::restart_recovery_attempts_forward_recovery_before_needs_attention` |
| pre-send reap resolves a shared row to `RolledBack`, releases its ticket, and never queues a resume | `migration_reaper::tests::shared_pre_send_reap_rolls_back_and_releases_the_ticket` |
| orphan sweep releases tickets of terminal/missing migrations and never a live attempt's ticket — including when a replay left a second, terminal row for the same operation id | `migration_shared::tests::orphan_sweep_releases_only_terminal_migrations_tickets` |

### 3.3 Ownership races found in the third review batch

Four windows could still defeat the recovery rules above. Each fix is a
guard that makes the decision and the write atomic, plus a test that fails
without the guard:

| Window | Fix | Test |
|---|---|---|
| The reaper classifies a shared row as pre-send, then the state machine writes `send_invoked_at` and enters the send path; the reaper's guarded UPDATE still matched the stale snapshot and rolled the migration back under a live send. | `mark_send_invoked` refreshes `updated_at`, and the reaper's terminal UPDATE re-checks the marker state it classified on (`send_invoked_at IS NULL` pre-send, `IS NOT NULL` post-send). Cleanup runs only after that UPDATE lands. | `migration_reaper::tests::pre_send_reap_loses_to_a_send_marker_written_after_the_scan` |
| `activate` consumed the handoff ticket fields, so a crash after activation but before completion left no way to link the destination's grant back to the operation; forward recovery refused and terminalised a completed cutover. | `handoff_operation_id` is retained across activation (inert: authority is state/owner/epoch) and recovery accepts a `handoff_active`/`held` row owned by the destination at the activated epoch. | `migration_shared::tests::forward_recovery_completes_when_activation_committed_before_the_crash` |
| The orphan sweep selected orphans and released tickets in two statements; a `RestartPreSend` retry reusing the operation id could prepare its ticket in between and lose it. | `release_prepared_handoffs_if_orphaned` repeats the "no non-terminal row for this operation" predicate inside the same `BEGIN IMMEDIATE` transaction as the release. | `volume_lease::tests::orphan_guarded_release_refuses_while_any_row_for_the_operation_is_active` |
| The synchronous preflight ran before the idempotency lookup, so a lost response became an unreplayable 409 once a heartbeat or inventory went stale. | A caller token that already identifies an accepted `MigrateVm` for this VM short-circuits the freshness-sensitive preflight; the replay path then enforces the same configuration and status checks as before. | `tests::test_lifecycle_migrate_vm_replays_an_accepted_shared_request` |

## 4. Deviations (lab-only, must not ship)

1. **Cloud Hypervisor capability.** Stock `v53.0` has no `CAP_NET_ADMIN`; the
   destination's State restore calls `SIOCSIFHWADDR` for the restored tap MAC
   unconditionally and fails `EPERM`. The lab installs CH with
   `cap_net_admin+ep` and sets `NoNewPrivileges=false` in the agent drop-in
   (file capabilities are ignored under `NoNewPrivileges`). Applied to both
   nodes for symmetry. E09-qual successor: netns/userns-scoped net-admin (E03
   direction) or NWD pre-setting the tap MAC plus an upstream CH patch that
   skips the ioctl when the MAC already matches.
2. **Serial mode on standby.** `serial_mode=Off` plus post-resume re-attach is an
   agent/runtime capability, not a configuration knob.
3. **Legacy authority.** Both agents run `authority_mode="legacy"`; core-managed
   `migrate_vm` refuses `UNIMPLEMENTED` in this lane.
4. **Dedicated CP.** The lab CP runs on `192.168.122.1:8445` from the worktree;
   the packaged CP was not touched.

## 5. Not run (lane owners)

| Not run here | Owner |
|---|---|
| 3-node and 5-node lanes; 100 consecutive migrations under CPU/memory/network/disk load | E09-qual (needs E03 VLAN lane) |
| Blackout measurement (`blackout_clock_verified`, p99 ≤ 5 s target ≤ 1 s) | E09-qual; this lane measured no blackout, so none is claimed |
| Concurrent drain / network partition during preflight, 5-node split-VM injection at scale | E09-qual |
| Runtime capability negotiation (contract §7 rule 2) | E09-qual |
| Destination capacity/CPU-baseline/export-identity preflight refusals | E09-qual (see §2 gaps) |
| `vm_observed_state` keying: one row per `vm_id` means a destination standby report can displace the source's row | E09-qual; the current preflight compares the row's `node_id` with the requested source and therefore **fails closed**, never open |
| Bare-metal E13 qualification | E13 |

## 6. Reproduce

The nodes are provisioned by the lab harness (two nested-KVM VMs, NFSv4.2 mount,
`wg0`, agents with `authority_mode="legacy"`, CP with
`[migration] network_cidr` and per-node `advertise_address`). The product-surface
steps are:

```bash
# start the guest on the source and confirm it is Running on chv-b
curl -s -X POST http://127.0.0.1:8099/v1/vms/mutate \
  -H "Authorization: Bearer $LAB_ADMIN_JWT" \
  -H 'content-type: application/json' \
  -d '{"vm_id":"<vm>","action":"start"}'

# migrate
curl -s -X POST http://127.0.0.1:8099/v1/vms/mutate \
  -H "Authorization: Bearer $LAB_ADMIN_JWT" \
  -H 'content-type: application/json' \
  -d '{"vm_id":"<vm>","action":"migrate","target_node_id":"chv-a",
       "mode":"shared_storage_memory"}'

# verify the handoff, not just the operation
sqlite3 cp.db "select phase, send_invoked_at from migrations order by rowid desc limit 1;"
sqlite3 cp.db "select owner_node_id, epoch, state from volume_lease;"
ssh chv-a 'cat /var/lib/chv/vms/<vm>/serial.log'   # guest boot id + canary
```

Success requires **all** of: `migrations.phase='Completed'`,
`volume_lease.owner_node_id` = destination with `epoch = source_epoch + 1` and
`state='held'`, the destination VMM running the same boot id/canary, and no VMM
process for that guest on the source.

## 7. Gates run for the review-fix batch

```bash
cargo fmt --all                                                        # clean
cargo nextest run --workspace --no-fail-fast                           # 4232 passed, 28 skipped
cargo test --workspace --doc                                           # ok
cargo clippy --workspace --all-targets -- -D warnings                  # clean
cargo build --workspace                                                # ok
cd ui && npm run build                                                 # ok
```

The E09-lab proof above was obtained from the binaries built at `58a8dd63`; the
review-fix batches change no phase semantics, only the durability/ownership/
admission invariants listed in §2, §3.1, and §3.2.
