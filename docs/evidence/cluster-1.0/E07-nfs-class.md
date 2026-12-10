# E07 — interim `nfs` storage class

**Status:** local/unit verification complete for the landed slice; the 3-node
and 5-node NFS lanes were **not run** in this environment (see “Not run”).
**Program:** `cluster-1.0`
**Epic:** [E07](../../plans/epics/cluster-1.0/E07-nfs-class.md)
**Contract:** [`chv-cluster-storage-profile-v1`](../../specs/contracts/chv-cluster-storage-profile-v1.md)
**ADRs:** [ADR-031](../../specs/adr/031-shared-storage-migration-substrate.md)
(interim class), ADR-028 (time-boxed deviation)
**Capability claim:** none. `nfs` remains interim, single-export, and
`legacy-stord`-owned. The control-plane lease **grant/epoch authority** is
implemented (E07.3/E07.4), but there is no export witness, no agent
acquire/release wiring, and no runtime pause/stop enforcement yet. No
multi-export support or production qualification is claimed.

## Environment

| Field | Value |
|---|---|
| Source | this worktree, branch `feat/e07-nfs`, base `406a6b59` plus the E07.5/E07.7 slice |
| OS | Linux (container host, one kernel) |
| Rust | workspace `rust-toolchain.toml` pin (1.98.1) |
| Database | SQLite in-memory through `run_migrations` |
| NFS server | none; no real export is mounted in this environment |
| CP + 3-node / 5-node KVM | not available in this environment |

## 1. Mount probe and inventory advertisement (E07.1)

The agent probes the operator-provided mount and reports
`NfsMountFacts` (`proto/controlplane/control-plane-node.proto`): path,
`server:/export`, `fsid`, fstype/version/options, writable, sparse-capable,
UID/GID, capacity/available, validation time, typed status, detail. The CP
persists one row per node (`crates/chv-controlplane-store/src/nfs_mounts.rs`)
and withdraws it when a report omits the mount or the node is tombstoned.

Proved by:

| Test | Proves |
|---|---|
| `chv-agent-core::nfs_mount::tests::parses_nfs4_mountinfo_and_super_options` | v4.1 mountinfo parsing |
| `chv-agent-core::nfs_mount::tests::parses_nfs3_mountinfo` | v3 fallback parsed with its version |
| `chv-agent-core::nfs_mount::tests::parses_non_nfs_fstype` | non-NFS fstype is not accepted |
| `chv-agent-core::nfs_mount::tests::nfs4_without_vers_defaults_to_4_1` | version default is explicit |
| `chv-agent-core::nfs_mount::tests::rejects_nfs_without_a_version` | unknown version refuses |
| `chv-agent-core::nfs_mount::tests::unmounted_temp_dir_reports_unmounted` | a plain directory is not a mount |
| `chv-agent-core::nfs_mount::tests::sparse_probe_writes_extent_ends_and_preserves_holes` | sparse qualification probe |
| `chv-agent-core::nfs_mount::tests::inflight_skip_facts_never_advertise` | single-flight skip is not advertised |
| `chv-agent-core::nfs_mount::tests::timeout_wrapper_returns_probe_hung_from_a_slow_probe` | a hung probe degrades, it does not hang the agent |
| `chv-controlplane-service::tests::report_node_inventory_persists_nfs_mount_facts` | inventory ingest persists the facts |
| `chv-controlplane-service::tests::absent_nfs_mount_deletes_previously_persisted_facts` | an omitted mount withdraws the class |
| `chv-controlplane-service::tests::unknown_nfs_status_ingests_as_unspecified_and_ineligible` | unknown status fails closed |
| `chv-controlplane-service::tests::absurdly_future_nfs_timestamp_is_clamped_to_now` | future-skew handling |
| `chv-controlplane-store::nfs_mounts::tests::round_trips_every_field` | durable round-trip |
| `chv-controlplane-store::nfs_mounts::tests::tombstoning_node_withdraws_facts` | removal withdraws facts in the same transaction |
| `chv-controlplane-store::nfs_mounts::tests::freshness_boundary_is_inclusive` / `freshness_rejects_unbounded_future_rows` | 45 s freshness bound and bounded future skew |

The real-mount probe (`probe_real_nfs_mount_when_configured`) is `#[ignore]`d
and belongs to the NFS-server lane.

## 2. Volume fields and create/open refusals (E07.2b / E07.2d)

`volumes.image_type` / `volumes.migratable` are dispatched to the agent, and
`nfs` is accepted only by the class gate that already serves
`local`/`local-file`/`localdisk`. `migratable=true` + qcow2 is refused at
create and at the open seam:

| Test | Proves |
|---|---|
| `chv-stord-backends::local::tests::nfs_raw_rule_matrix` | the raw/qcow2 × migratable matrix |
| `chv-stord-backends::local::tests::nfs_locator_requires_mount_path_and_fsid` | the export identity option contract is mandatory |
| `chv-stord-backends::local::tests::nfs_locator_refuses_parent_directory_traversal` / `nfs_locator_refuses_sibling_with_a_shared_string_prefix` / `nfs_locator_refuses_symlink_escape_from_the_mount` | locator containment |
| `chv-agent-core::agent_server::tests::create_volume_refuses_nfs_identity_errors_before_opening` | create refuses before I/O |
| `chv-agent-core::agent_server::tests::create_vm_refuses_an_nfs_disk_without_the_export_identity` | VM create refuses a malformed NFS disk |
| `chv-controlplane-service::orchestrator::tests::build_agent_vm_spec_refuses_migratable_qcow2_disk` | qcow2 + migratable refuses before dispatch |
| `chv-controlplane-store::nfs_mounts::tests::placement_gate_refuses_missing_stale_and_future_facts` | missing/stale/future facts refuse |
| `chv-controlplane-store::nfs_mounts::tests::placement_gate_refuses_ineligible_exports` | unmounted/non-writable/non-sparse exports refuse |
| `chv-controlplane-store::nfs_mounts::tests::placement_gate_requires_the_class_to_be_advertised_and_accepts_a_fresh_export` | unadvertised class refuses; fresh eligible export passes |

## 5. Capacity and health (E07.5)

**Create refusal.** After the existing fresh-facts gate, an `nfs` create
compares the volume's authoritative `volumes.capacity_bytes` with the same
facts record's `available_bytes` (`f_bavail` at the agent). A short export
refuses with `ChvError::ResourceExhausted` and the reason
`NFS_CAPACITY_EXHAUSTED: volume …, requested …, available …`. There is no
percentage margin in this path; the offline copy tool owns the watermark.
Delete passes no capacity request — a reclaim is never blocked by a full
export.

**stord `ENOSPC`.** Any volume-create/open error that is
`ErrorKind::StorageFull` or `ENOSPC` maps through one helper
(`capacity_exhausted_error`): class `nfs` gets the `NFS_CAPACITY_EXHAUSTED:`
prefix; other classes get `CAPACITY_EXHAUSTED:`; every other errno keeps its
existing mapping. This covers parent-directory creation, seed copy, sparse
`set_len`, and the migration receiver's create/size path.

**Health.** `GetVolumeHealth` is unchanged because the honest minimal behaviour
already holds: with a session it returns the backend health (and the backend
error text on failure); without a session it returns `unknown`/`closed`. It does
**not** invent a healthy value. Reporting export capacity per volume would
require the session to carry the storage class/export identity, which the stord
session table does not have; adding that is new state and is deliberately not
done in this slice.

Proved by:

| Test | Proves |
|---|---|
| `chv-controlplane-service::orchestrator::tests::create_volume_nfs_dispatch_refuses_below_fresh_available_capacity` | roomy request dispatches (one RPC); short request is refused before any RPC, naming volume/request/availability |
| `chv-controlplane-service::orchestrator::tests::create_volume_nfs_stale_facts_refuse_before_capacity` | stale facts keep `NFS_FACTS_STALE`; capacity never masks freshness |
| `chv-controlplane-service::orchestrator::tests::create_volume_nfs_dispatch_without_facts_never_calls_the_agent` | missing facts keep the existing refusal |
| `chv-controlplane-service::orchestrator::tests::nfs_capacity_refusal_is_inclusive_at_the_available_boundary` | `available >= requested` passes; below refuses with the typed reason |
| `chv-controlplane-store::nfs_mounts::tests::placement_gate_refuses_missing_stale_and_future_facts` | stale/missing facts are the gate's typed refusal, not capacity |
| `chv-stord-backends::local::tests::capacity_exhausted_error_maps_enospc_per_class` | both `StorageFull` and raw `ENOSPC` map; `nfs` prefix; generic other-class reason; non-ENOSPC unchanged |
| `chv-stord-core` `smoke::open_close_health_list_smoke` | health is backend-derived while open and `closed` after close |

## 6. Delete carries the export identity (E07.2c)

`DeleteVolume` for `nfs` re-resolves the node's facts at dispatch and carries
the same `mount_path`/`fsid`/`image_type`/`migratable` block as create; the
stord destroy path validates the option contract, locator containment, and the
export fence before unlinking. Missing/stale facts refuse the delete with
`BackendUnavailable` (retryable), never a guessed path.

| Test | Proves |
|---|---|
| `chv-controlplane-service::orchestrator::tests::delete_volume_nfs_dispatch_carries_the_export_identity` | byte-exact identity block on the delete carrier |
| `chv-controlplane-service::orchestrator::tests::delete_volume_nfs_dispatch_without_facts_never_calls_the_agent` | no guessed path; retryable refusal |
| `chv-stord-backends::local::tests::nfs_destroy_with_options_and_verified_export_unlinks` | verified export unlinks the file |
| `chv-stord-backends::local::tests::nfs_destroy_without_options_is_refused_and_keeps_the_file` / `nfs_destroy_requires_every_option_in_the_contract` | missing identity never unlinks |
| `chv-stord-backends::local::tests::nfs_destroy_refuses_an_unmounted_export_without_unlinking` / `nfs_destroy_refuses_an_identity_mismatch_without_unlinking` | fence failures never orphan intent |
| `chv-stord-backends::local::tests::nfs_destroy_absent_file_on_a_verified_export_is_idempotent` | replay is idempotent |
| `chv-agent-core::agent_server::tests::delete_volume_threads_the_nfs_export_identity_into_destroy` | identity reaches the backend |

## 2d. O_DIRECT for migratable disks (E07.2d)

The control plane sets `direct=true` on a disk only when it is `nfs` **and**
`migratable`; a non-migratable or non-`nfs` disk omits the key entirely
(absence is the buffered default, never `"direct":false`). The agent reads the
wire flag exactly and refuses `direct=true` together with an `nfs` qcow2 block
at the single open seam.

| Test | Proves |
|---|---|
| `chv-controlplane-service::orchestrator::tests::build_agent_vm_spec_shapes_nfs_identity_and_requires_fresh_facts` | migratable NFS disk emits `direct:true`; non-migratable omits it; fresh facts required |
| `chv-controlplane-service::orchestrator::tests::build_agent_vm_spec_embeds_volume_backend_class` | the nfs block and `direct` key are additive and ordered after the block |
| `chv-agent-core::spec::tests::direct_io_reads_the_cp_wire_shape_exactly` | agent does not infer `direct` |
| `chv-agent-core::spec::tests::direct_with_qcow2_nfs_is_refused_at_the_open_seam` | incoherent pair refused |
| `chv-agent-core::spec::tests::direct_false_and_non_nfs_direct_are_accepted` | opt-out and other classes stay valid |

## Lease authority (E07.3/E07.4)

**Scope of this slice.** The control-plane database is now the durable
single-writer arbiter (D-CL1). `volume_lease` (migration
`0079_volume_lease.sql`) stores one row per committed grant; a partial unique
index on `volume_id WHERE released_unix_ms IS NULL` allows at most one live
claim, and the single live row may carry a `handoff_prepared` destination
ticket. The store module is `chv-controlplane-store::volume_lease`; the gRPC
surface is the additive `VolumeLeaseService` in
`proto/controlplane/control-plane-node.proto`, served on the mTLS node channel
with `make_intercept` and mandatory peer-identity pinning.

**Agent surface and trust boundary.** Agents may call `AcquireVolumeLease`
(write / `handoff_prepare`), `RenewVolumeLease`, `ReleaseVolumeLease`, and
`GetVolumeLease` only. There is deliberately **no** `ActivateVolumeLease` RPC.
Promoting a prepared destination is a control-plane-internal store operation
reserved for the E09 orchestrator, which calls it after verifying from its own
observed state that the source VM is paused/stopped (or after a recorded
BMC/PDU fence). The destination agent cannot assert that its source stopped;
accepting that boolean from a peer would hand `E+1` write authority to a
destination while the source still writes — a split-brain.

**Epochs.** Allocation is `max(epoch, handoff_epoch) + 1` over **all** rows for
the volume, released rows and aborted tickets included. A released epoch is
never reissued; an aborted handoff ticket's epoch is never reissued either
(the next grant skips it).

### Implemented state model

| From | Operation | Condition | To / result |
|---|---|---|---|
| absent | `Acquire(Write)` | — | `held` at `max+1` (fresh volume: epoch 1) |
| `held(E)` | `Acquire(Write)` | same owner | idempotent renewal at `E`; `expires = now + 30 s` |
| `held(E)` | `Acquire(Write)` | other node | refused `NFS_LEASE_HELD` naming holder and `E` |
| `held(E)` | `Acquire(HandoffPrepare)` | other node, no ticket | `handoff_prepared`; source keeps writer at `E`; ticket at `max+1` |
| `handoff_prepared` | `Acquire(HandoffPrepare)` | same destination | idempotent replay |
| `handoff_prepared` | `Acquire(Write)` | any other node | refused `NFS_LEASE_HELD` |
| `handoff_prepared` | `Release(ticket, handoff_epoch)` | destination | ticket marked aborted; source keeps `held(E)`; replay is success |
| `handoff_prepared` | `Activate` (store, CP-internal) | E09 orchestrator, destination + ticket epoch + its own source-stopped verification | `handoff_active`, owner = destination, epoch = ticket epoch, ticket cleared. No agent RPC exposes this. |
| `held`/`handoff_prepared`/`handoff_active` | `Renew` | owner + current epoch | TTL extended; no epoch change |
| any live | `Release(owner epoch)` | owner + current epoch | row marked released; history retained; replay is success |
| `fenced`/`suspect` | any transition | — | refused; no v1 operator override |

Expiry alone never frees a volume: `expires_unix_ms` is recorded, but a second
node is still refused while the live row exists. `GetVolumeLease` returns an
absent `lease` message for an unleased volume; it never invents a `free` or
healthy lease.

### Refusal table (implemented)

| Code | Condition | `ChvError` class | gRPC |
|---|---|---|---|
| `NFS_LEASE_HELD` | another node holds the live claim (or a different destination holds the one ticket) | `Conflict` | `ALREADY_EXISTS` |
| `NFS_LEASE_STALE` | renew/release (and CP-internal activation) epoch does not match the current authority | `StaleGeneration` | `FAILED_PRECONDITION` |
| `NFS_LEASE_FENCED` | the live claim is fenced, or renewal finds no live claim (authority lost) | `StaleGeneration` | `FAILED_PRECONDITION` |
| `NFS_LEASE_SUSPECT` | the live claim is suspect (operator override) | `FailedPrecondition` | `FAILED_PRECONDITION` |
| `NFS_LEASE_NOT_PREPARED` | CP-internal activation without a live `handoff_prepared` ticket | `FailedPrecondition` | n/a — CP-internal, no agent RPC |
| `NFS_LEASE_NOT_DESTINATION` | CP-internal activation by a node that does not hold the ticket | `FailedPrecondition` | n/a — CP-internal, no agent RPC |
| `NFS_LEASE_SOURCE_RUNNING` | CP-internal activation without the orchestrator's positive source-stopped verification | `FailedPrecondition` | n/a — CP-internal, no agent RPC |
| `NFS_LEASE_INVALID` | empty operation id, handoff destination == source, malformed purpose | `InvalidArgument` | `INVALID_ARGUMENT` |

All of these codes are now listed in
`chv-cluster-storage-profile-v1` §5. `NFS_LEASE_NOT_PREPARED`,
`NFS_LEASE_NOT_DESTINATION`, and `NFS_LEASE_SOURCE_RUNNING` are CP-internal
activation refusals: the store emits them, but no agent-facing RPC can reach
them because activation is not exposed. They are documented so the E09
orchestrator and its logs use the same vocabulary, not as agent-observable
statuses.

### Tests that prove the rules

| Test | Proves |
|---|---|
| `chv-controlplane-store::volume_lease::tests::fresh_acquire_is_epoch_one_and_released_epochs_are_never_reused` | fresh = epoch 1; release → epoch 2 → epoch 3; released rows retained |
| `chv-controlplane-store::volume_lease::tests::same_owner_acquire_renews_the_same_epoch_and_extends_expiry` | same-owner acquire renews without bumping |
| `chv-controlplane-store::volume_lease::tests::two_nodes_race_and_exactly_one_wins` | two concurrent acquires on one SQLite pool: exactly one `held`, loser `NFS_LEASE_HELD`, one live row |
| `chv-controlplane-store::volume_lease::tests::expiry_alone_never_transfers_authority` | second node still refused long after `expires_at` |
| `chv-controlplane-store::volume_lease::tests::handoff_prepare_grants_a_non_writable_ticket_and_activation_switches_the_writer` | ticket at `E+1` no write authority; third node refused; the **CP-internal** activation primitive needs evidence/destination/epoch; destination becomes writer |
| `chv-controlplane-store::volume_lease::tests::destination_ticket_release_aborts_the_handoff_and_the_source_keeps_its_epoch` | ticket release keeps source `held(E)`; replay idempotent; re-prepared ticket skips the aborted epoch |
| `chv-controlplane-store::volume_lease::tests::release_then_acquire_after_a_prepared_handoff_skips_the_aborted_ticket_epoch` | an aborted ticket epoch is never reissued |
| `chv-controlplane-store::volume_lease::tests::stale_epoch_is_refused_for_renew_release_and_activate` | stale epoch → `NFS_LEASE_STALE` / `StaleGeneration` |
| `chv-controlplane-store::volume_lease::tests::owner_release_is_idempotent_and_missing_claim_release_succeeds` | release replay and never-leased release succeed |
| `chv-controlplane-store::volume_lease::tests::fenced_and_suspect_authority_refuse_every_transition` | fenced/suspect refuse acquire, renew, and release |
| `chv-controlplane-store::volume_lease::tests::handoff_prepare_without_a_live_claim_is_invalid_and_missing_parents_are_not_found` | no source-less ticket; FK parents checked |
| `chv-controlplane-service::volume_lease::tests::volume_lease_acquire_and_get_report_the_committed_grant` | wire grant fields and `Get` projection |
| `chv-controlplane-service::volume_lease::tests::volume_lease_get_absent_is_unknown_not_a_free_healthy_lease` | absent claim is not invented as free |
| `chv-controlplane-service::volume_lease::tests::volume_lease_held_conflict_maps_to_already_exists_and_names_the_holder` | `NFS_LEASE_HELD` → `ALREADY_EXISTS`, holder/epoch in the message |
| `chv-controlplane-service::volume_lease::tests::volume_lease_stale_epoch_maps_to_failed_precondition` | `NFS_LEASE_STALE` → `FAILED_PRECONDITION` |
| `chv-controlplane-service::volume_lease::tests::volume_lease_fenced_and_suspect_map_to_failed_precondition` | `FENCED`/`SUSPECT` refusals map correctly |
| `chv-controlplane-service::volume_lease::tests::volume_lease_handoff_prepare_returns_a_non_writable_ticket` | the agent-facing ticket is `handoff_prepared` at `E+1`, and its holder cannot write or renew |
| `chv-controlplane-service::volume_lease::tests::volume_lease_release_is_idempotent_at_the_service_boundary` | service release replay |
| `chv-controlplane-service::volume_lease::tests::volume_lease_rpc_requires_a_peer_identity` | unauthenticated acquire fails closed |
| `chv-controlplane-service::volume_lease::tests::volume_lease_invalid_purpose_and_missing_parents_do_not_leak_internals` | invalid input/not-found never expose store internals |

### Not yet implemented (must not be claimed)

- **stord export witness**: no `.chv/leases/<volume_id>.lease` write/compare,
  no `NFS_LEASE_FENCED` on a higher witness epoch, no split-brain refusal.
- **Agent wiring**: no agent `AcquireVolumeLease`/`ReleaseVolumeLease` call
  site, no witness write, no epoch recorded in observed state.
- **Activation RPC**: intentionally none. `VolumeLeaseRepository::activate` is
  CP-internal; the E09 orchestrator must verify the source stopped before
  calling it. Adding an agent-facing activation RPC would be a split-brain
  regression, not a feature.
- **Runtime enforcement**: no pause/stop after `t_self_pause = 30 s` of failed
  renewal, no `write_unfenced` report.
- **Attach/detach and destroy gating**: no `OpenVolume`/attach lease check, no
  `expected_generation` destroy guard built on this row.
- **Operator reconciliation**: `fenced`/`suspect` rows can only be produced by
  a future slice; no `force-release`/override RPC exists, and v1 deliberately
  refuses rather than guessing.
- **CP restart / HA reconciliation** of in-flight handoffs.
- **Metrics/audit**: no lease-specific metric increment at this layer; the
  decision is logged (`info`) with `volume_id`, `epoch`, `holder`, and code.

## Refusal matrix (epic §8)

| Code | Condition | Status in this slice |
|---|---|---|
| `NFS_EXPORT_UNMOUNTED` | path is not a mountpoint or the export is gone | implemented: probe status, placement gate, stord open/destroy fence |
| `NFS_FACTS_STALE` | no report, older than the inventory bound, future-skewed, or class unadvertised | implemented at create/delete/VM dispatch |
| `NFS_EXPORT_IDENTITY_MISMATCH` | `mount_source`/`fsid` differs | implemented as a typed reason at the stord export fence; currently carried by `BackendUnavailable`, not `Conflict` |
| `NFS_LEASE_HELD` | another node holds a live lease | CP grant/epoch authority implemented; witness/agent enforcement pending |
| `NFS_LEASE_STALE` | recorded epoch behind the CP grant | CP renew/release epoch check implemented (and CP-internal activation checks its ticket epoch); agent witness comparison pending |
| `NFS_WRONG_IMAGE_TYPE` | qcow2 requested for `migratable=true` | implemented at create and open seam (`InvalidArgument`) |
| `NFS_BUFFERED_IO_NOT_MIGRATABLE` | migratable disk not opened with `direct=true` | **not implemented**: `direct=true` is emitted and the incoherent pair is refused, but no preflight reads persisted config yet |
| `NFS_LEASE_FENCED` | caller presents a stale epoch | CP refusal of a fenced claim implemented; export witness / higher-witness-epoch detection pending (stord) |
| `NFS_CAPACITY_EXHAUSTED` | fresh free space below request, or `ENOSPC` | implemented in CP create dispatch and stord create/open (`ResourceExhausted`) |
| `NFS_UID_MISMATCH` | probe file ownership differs from the cluster identity | **not implemented**: UID/GID are reported, not compared |

## Commands and results

```bash
cargo fmt --all
cargo test -p chv-controlplane-service nfs
cargo test -p chv-controlplane-store nfs
cargo test -p chv-controlplane-store volume_lease
cargo test -p chv-controlplane-service volume_lease
cargo build -p control-plane-node-api
cargo test -p chv-stord-backends
cargo test -p chv-agent-core nfs
cargo test -p chv-stord-core --test smoke
cargo clippy -p chv-controlplane-service -p chv-stord-backends \
  -p chv-controlplane-store --all-targets -- -D warnings
python3 -B scripts/check-docs-links.py
```

| Command | Result |
|---|---|
| `cargo fmt --all` | clean |
| `chv-controlplane-service nfs` | 18 passed, 0 failed |
| `chv-controlplane-store nfs` | 11 passed, 0 failed |
| `chv-controlplane-store volume_lease` | 11 passed, 0 failed |
| `chv-controlplane-service volume_lease` | 9 passed, 0 failed |
| `cargo build -p control-plane-node-api` | clean |
| `chv-stord-backends` | 125 passed, 0 failed, 3 ignored (unit); `lvm_real` 11 ignored (root-gated) |
| `chv-agent-core nfs` | 53 passed, 0 failed, 1 ignored (real NFS probe) |
| `chv-stord-core --test smoke` | 15 passed, 0 failed |
| clippy (three crates, all targets, `-D warnings`) | clean |
| `check-docs-links.py` | OK (16 files) |

## Not run

The lease **grant/epoch authority** (E07 items 3–4) is implemented and
unit-tested; the export witness, agent call sites, and runtime enforcement are
not. The lanes below remain open.

| Lane / item | Why | Owner |
|---|---|---|
| Two-host acquire race over a real NFS export | only the SQLite/database race is proven here; no multi-host lane | E07 / E13 |
| Attach/detach lease enforcement, destroy lease guard (E07 item 6) | requires the lease substrate above | E07 / E09 |
| `NFS_BUFFERED_IO_NOT_MIGRATABLE` preflight over persisted config | not implemented in this slice | E09 |
| 3-node lane: same mount/export on three hosts, create raw, attach, detach, destroy | no multi-host KVM + NFS server here | E07 / E13 |
| 5-node lane: simultaneous attach race, NFS disconnect during I/O, degraded health | no multi-host KVM + NFS server here | E07 / E13 |
| Real-mount probe and real `ENOSPC` fill | no export/root-gated harness here; the mapping is unit-tested directly | E13 |
| Live migration on shared storage | E09 | E09 |

A single-kernel container run is not `MULTI-HOST-VERIFIED`; these lanes remain
open and this file makes no such claim.
