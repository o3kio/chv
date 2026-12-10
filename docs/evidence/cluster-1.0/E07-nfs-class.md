# E07 — interim `nfs` storage class

**Status:** local/unit verification complete for the landed slice; the 3-node
and 5-node NFS lanes were **not run** in this environment (see “Not run”).
**Program:** `cluster-1.0`
**Epic:** [E07](../../plans/epics/cluster-1.0/E07-nfs-class.md)
**Contract:** [`chv-cluster-storage-profile-v1`](../../specs/contracts/chv-cluster-storage-profile-v1.md)
**ADRs:** [ADR-031](../../specs/adr/031-shared-storage-migration-substrate.md)
(interim class), ADR-028 (time-boxed deviation)
**Capability claim:** none. `nfs` remains interim, single-export, and
`legacy-stord`-owned. No lease enforcement, multi-export support, or
production qualification is claimed.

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

## Refusal matrix (epic §8)

| Code | Condition | Status in this slice |
|---|---|---|
| `NFS_EXPORT_UNMOUNTED` | path is not a mountpoint or the export is gone | implemented: probe status, placement gate, stord open/destroy fence |
| `NFS_FACTS_STALE` | no report, older than the inventory bound, future-skewed, or class unadvertised | implemented at create/delete/VM dispatch |
| `NFS_EXPORT_IDENTITY_MISMATCH` | `mount_source`/`fsid` differs | implemented as a typed reason at the stord export fence; currently carried by `BackendUnavailable`, not `Conflict` |
| `NFS_LEASE_HELD` | another node holds a live lease | **not implemented** (E07 items 3–4) |
| `NFS_LEASE_STALE` | recorded epoch behind the CP grant | **not implemented** (E07 items 3–4) |
| `NFS_WRONG_IMAGE_TYPE` | qcow2 requested for `migratable=true` | implemented at create and open seam (`InvalidArgument`) |
| `NFS_BUFFERED_IO_NOT_MIGRATABLE` | migratable disk not opened with `direct=true` | **not implemented**: `direct=true` is emitted and the incoherent pair is refused, but no preflight reads persisted config yet |
| `NFS_LEASE_FENCED` | caller presents a stale epoch | **not implemented** (E07 items 3–4) |
| `NFS_CAPACITY_EXHAUSTED` | fresh free space below request, or `ENOSPC` | implemented in CP create dispatch and stord create/open (`ResourceExhausted`) |
| `NFS_UID_MISMATCH` | probe file ownership differs from the cluster identity | **not implemented**: UID/GID are reported, not compared |

## Commands and results

```bash
cargo fmt --all
cargo test -p chv-controlplane-service nfs
cargo test -p chv-controlplane-store nfs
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
| `chv-stord-backends` | 125 passed, 0 failed, 3 ignored (unit); `lvm_real` 11 ignored (root-gated) |
| `chv-agent-core nfs` | 53 passed, 0 failed, 1 ignored (real NFS probe) |
| `chv-stord-core --test smoke` | 15 passed, 0 failed |
| clippy (three crates, all targets, `-D warnings`) | clean |
| `check-docs-links.py` | OK (16 files) |

## Not run

| Lane / item | Why | Owner |
|---|---|---|
| Lease record, epoch allocation, grant RPCs (E07 items 3–4) | not implemented in this slice | E07 / E09 |
| Attach/detach lease enforcement, destroy lease guard (E07 item 6) | requires the lease substrate above | E07 / E09 |
| `NFS_BUFFERED_IO_NOT_MIGRATABLE` preflight over persisted config | not implemented in this slice | E09 |
| 3-node lane: same mount/export on three hosts, create raw, attach, detach, destroy | no multi-host KVM + NFS server here | E07 / E13 |
| 5-node lane: simultaneous attach race, NFS disconnect during I/O, degraded health | no multi-host KVM + NFS server here | E07 / E13 |
| Real-mount probe and real `ENOSPC` fill | no export/root-gated harness here; the mapping is unit-tested directly | E13 |
| Live migration on shared storage | E09 | E09 |

A single-kernel container run is not `MULTI-HOST-VERIFIED`; these lanes remain
open and this file makes no such claim.
