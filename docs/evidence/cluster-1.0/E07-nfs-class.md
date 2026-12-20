# E07 — interim `nfs` storage class

**Status:** local/unit verification complete for the landed slice, including
the E07 portable export registry/resolver (#893), a two-node nested-KVM lab
lane over a real NFS export (§“Real-export lab lane”), and a three-host
(CP + two enrolled agents) nested-KVM NFS lane at `1d9f56a5` (§“Three-host
nested-KVM lane, 2026-12-12”); the 5-node NFS lane and a cross-host /
different-mount-path runtime lane for the portable `export_ref` resolver were
**not run** in this environment (see “Not run”).
**Program:** `cluster-1.0`
**Epic:** [E07](../../plans/epics/cluster-1.0/E07-nfs-class.md)
**Contract:** [`chv-cluster-storage-profile-v1`](../../specs/contracts/chv-cluster-storage-profile-v1.md)
**ADRs:** [ADR-031](../../specs/adr/031-shared-storage-migration-substrate.md)
(interim class), ADR-028 (time-boxed deviation)
**Capability claim:** `[CODE-SUPPORTED, UNQUALIFIED]` — none. `nfs` remains
interim and `legacy-stord`-owned; no multi-export support or production
qualification is claimed. The
control-plane lease **grant/epoch authority**
(E07.3/E07.4), the **stord export witness** (E07.3), the **agent
acquire-before-open / release-after-close wiring** (E07.3), and the **agent
renewal + local self-pause** (E07.3) are implemented. The same manager,
witness, renewal worker, and a lease pauser are wired into **core-native**
as well as the legacy and Core-managed compositions. Core-managed is the
configured default and the mode the cluster lanes run; core-native is a
selectable, separately verified mode (unit/helper coverage only).
The agent now implements the full D-CL1 pause → stop → `write_unfenced`
ladder: an unconfirmed pause is followed by a hard stop under the distinct
`lease-unfenced` operation id, and if neither is confirmed the agent reports
`write_unfenced`. The 10 s + 10 s ladder runs in a dedicated supervised
enforcement worker, so the 5 s renewal tick only dispatches it and never blocks
on a hung VMM call. `ReportVolumeLeaseViolation` durably closes an
owned volume as `suspect` and refuses all new grants/renewals/releases/
activation (`NFS_LEASE_SUSPECT`) until operator reconciliation. An operator
can now force-release a `suspect`/`fenced` row through an admin-only route
that requires the inspected holder + epoch, a second confirmation re-typing
the holder (and, for `suspect`, echoing the row's durable
`violation_reason`), and a non-empty reason (recorded as durable evidence); a
healthy `held` row is refused. This is an operator attestation, not a
mechanical proof of death: a partitioned holder can keep writing until its
renewal ladder self-pauses, and the epoch fence bounds the window. There is no
shared read-only `nfs` mode. Core-managed attach/detach is wired end to end through
the durable journal — the CP carrier supplies the validated `nfs` block, the
authority appends/removes the attachment, and the runtime opens under the
lease before hot-plugging `add_disk` / removing the device and releasing on
detach. The portable `export_ref` registry/resolver (#893) is implemented
(§“Portable export registry/resolver (E07, #893)”): admin-owned `exports` rows
hold the immutable canonical `(server, export_path)` identity, volumes opt in
with `volumes.export_ref`, and BFF/lifecycle/orchestrator gates resolve that
linkage on placement and cleanup paths. `export_ref` proves canonical identity
linkage only, not dataset/fsid lineage; E08 locator/copy/commit remains
unimplemented, and the cross-host / different-mount-path runtime lane has not
been run ([spec §9.8](../../specs/cluster/nfs-shared-storage-spec.md)).
Destroy **is**
gated by the live CP lease at accept, at dispatch, and by the agent's
fail-closed release confirmation (CP release accepted, no local live open
remaining, no cached hint surviving; contract §4 rule 10; see "Destroy gate"
below). The
contract §4 rule 10 `expected_generation` precondition is enforced end-to-end:
the BFF requires the caller's generation and compares it to
`volume_desired_state.desired_generation` inside the tombstone transaction,
the operation journals it, dispatch refuses an operation without it, and the
agent requires equality with the generation it last observed for the volume
(an unobserved volume fails closed). For a volume created or attached before
the agent recorded volume generations, dispatch first backfills that
observation over the authenticated, side-effect-free
`ObserveVolumeGeneration` RPC with the operation's journaled caller value; the
BFF's accept-time comparison remains the authoritative guard and the agent
check stays defense in depth. A same-key retry replays only the identical
payload: a delete retry that presents a different `expected_generation` is a
typed 409 `CONFLICT`, never a replay of the original outcome. The Core-managed
open path now carries the
validated `nfs` export identity and the O_DIRECT intent through the Core
definition and shapes the same absolute locator/option map as the legacy
sites; a read-only `nfs` disk is refused at the Core resource seam before any
CP grant or stord contact (§2e). No multi-export support or production
qualification is claimed.

## Environment

| Field | Value |
|---|---|
| Source | branch `feat/e07-nfs` at `6ed3d00c`: base `0bbef063` plus the renewal/self-pause, core-native composition, and deep-review fix slices (hint persistence, concurrent-open refusal, one shared create unwind, live-open/pending-release accounting, all-disk preflight, cancellation-safe cleanup, Core vsock teardown), then E01 `7064aa42` integrated through merge `ceb712a9`, then `6ed3d00c` (create-provisioning repair reason) |
| OS | Linux (container host, one kernel) |
| Rust | workspace `rust-toolchain.toml` pin (1.98.1) |
| Database | SQLite in-memory through `run_migrations` (unit); a file-backed lab CP for the real-export lane |
| NFS server | none for the unit/integration suites; the earlier two-node lab lane mounts `192.168.122.1:/` at `/mnt/chv-shared` (the later three-host lane uses `192.168.123.1:/srv/chv-shared`, below) |
| KVM | unit suites on the container host; the earlier lab lane runs two nested-KVM hypervisor VMs (`chv-a`, `chv-b`); the later lane runs three (CP + two agents) |
| CP + 3-node / 5-node KVM | the earlier lane is a 2-node control plane; the later three-host lane is recorded below; a 5-node lane is not available in this environment |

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

**stord copy-time `ENOSPC` (#946).** The snapshot/clone/restore copy path maps
through `copy_capacity_error`, which threads the operation kind and the storage
class into the reason: an `nfs`-class volume gets `NFS_CAPACITY_EXHAUSTED: … for
snapshot|clone|restore`; a `local`-class clone gets the `CLONE_CAPACITY`
contract refusal (the same code as the pre-copy check); local snapshot/restore
keep `CAPACITY_EXHAUSTED:`. The class is persisted on the stord session and
rehydrated after a restart. Today #968 fences `nfs` snapshot/clone **sources**
before any copy, so the reachable `nfs` copy path is restore; the mapping is in
place for E11 when shared-storage copy destinations land.

**Health.** `GetVolumeHealth` is unchanged because the honest minimal behaviour
already holds: with a session it returns the backend health (and the backend
error text on failure); without a session it returns `unknown`/`closed`. It does
**not** invent a healthy value. The session now persists the storage class
(#946), but per-volume export capacity reporting would also need the export
identity; that remains new state and is deliberately not done in this slice.

Proved by:

| Test | Proves |
|---|---|
| `chv-controlplane-service::orchestrator::tests::create_volume_nfs_dispatch_refuses_below_fresh_available_capacity` | roomy request dispatches (one RPC); short request is refused before any RPC, naming volume/request/availability |
| `chv-controlplane-service::orchestrator::tests::create_volume_nfs_stale_facts_refuse_before_capacity` | stale facts keep `NFS_FACTS_STALE`; capacity never masks freshness |
| `chv-controlplane-service::orchestrator::tests::create_volume_nfs_dispatch_without_facts_never_calls_the_agent` | missing facts keep the existing refusal |
| `chv-controlplane-service::orchestrator::tests::nfs_capacity_refusal_is_inclusive_at_the_available_boundary` | `available >= requested` passes; below refuses with the typed reason |
| `chv-controlplane-store::nfs_mounts::tests::placement_gate_refuses_missing_stale_and_future_facts` | stale/missing facts are the gate's typed refusal, not capacity |
| `chv-stord-backends::local::tests::capacity_exhausted_error_maps_enospc_and_edquot_per_class` | both `StorageFull`/`ENOSPC` and `QuotaExceeded`/`EDQUOT` map; `nfs` prefix; generic other-class reason; non-capacity unchanged |
| `chv-stord-backends::local::tests::copy_error_for_an_nfs_class_names_nfs_capacity_exhausted` | the copy path (snapshot/clone/restore) names `NFS_CAPACITY_EXHAUSTED` for an `nfs` class and never the clone code |
| `chv-stord-core` `smoke::hydrated_nfs_session_class_names_nfs_capacity_on_restore` | the class survives a restart: a hydrated `nfs` session makes a restore copy failure name `NFS_CAPACITY_EXHAUSTED` |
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

## 2e. Core-managed definition and open (E07 follow-up)

Core-managed is the configured default and the mode the cluster lanes run, so
an `nfs` disk has to survive the Core definition and the Core executor, not
only the legacy `DiskSpec` path. The definition now models what the CP already
emits:

- `cellhv_core_types::StorageAttachmentRef` carries `nfs_mount_path`,
  `nfs_fsid`, `image_type`, `migratable`, and `direct`. Every field is
  `Option` with `#[serde(default, skip_serializing_if = "Option::is_none")]`,
  on both the public struct and its `RawStorageAttachmentRef` `try_from`
  mirror, for the same journal-compatibility reason as `backend_class`: a
  pre-E07 definition (no keys) still deserializes to `None`, and an
  identity-bearing definition round-trips. `validate()` additionally requires
  the four identity fields all-or-nothing; it invents no class restriction
  beyond that invariant.
- `legacy_core_adapter::convert_create_spec` carries the four identity fields
  and `direct` into the definition. It no longer refuses a `direct=true`
  legacy disk; every other legacy field Core cannot model (`nics.tap_name`,
  …) is still refused rather than dropped.
- `core_runtime::open_and_attach_volume` builds
  `{nfs_mount_path}/{volume_id}.img` and the four locator options for
  `backend_class == "nfs"`, passes the definition's real `direct` into the
  hypervisor disk config, and passes `storage.read_only` through
  `HostResourceController::open_volume`. Non-`nfs` opens keep the historical
  VM-directory locator, size/seed option map, and buffered default.
- The option keys have one producer:
  `chv_hypervisor_api::resources::nfs_locator_options` (with
  `nfs_volume_locator`), in the low crate both `chv-agent-core` and
  `chv-agent-runtime-ch` depend on. `NfsVolumeSpec::locator_options` /
  `volume_locator` delegate to it, so create/open/reconcile/destroy and the
  Core path cannot drift; the legacy option map is byte-identical.
- `cellhv-nodecache-migration` also carries the identity and `direct` across
  the legacy-cache import, so a migrated Core definition does not lose them.
- A read-only `nfs` disk through the Core resource seam is refused
  `NFS_READ_ONLY_UNSUPPORTED` (`InvalidArgument`) by `grant_for_open` before
  the CP is contacted, and therefore before any stord open. This closes the
  gap where the seam hard-coded `read_only = false`; the refusal text and the
  CP-side check are unchanged.

Proved by:

| Test | Proves |
|---|---|
| `cellhv-core-types::tests::storage_attachment_nfs_identity_and_direct_are_serde_additive` | a definition without the new keys deserializes to `None` identity; one with them (and `direct`) round-trips through the raw struct; a partial identity is rejected |
| `chv-hypervisor-api::resources::tests::nfs_locator_options_emit_the_exact_backend_contract` | the shared producer emits exactly the four contract keys and refuses malformed identity values |
| `chv-hypervisor-api::resources::tests::nfs_volume_locator_joins_the_validated_mount_and_refuses_unsafe_ids` | the shared locator is `{mount}/{volume_id}.img` and refuses unsafe ids |
| `chv-agent-core::legacy_core_adapter::tests::create_carries_direct_and_the_nfs_export_identity_into_the_core_definition` | `direct=true` and all four identity fields convert and round-trip; a non-`nfs` disk stays absent/buffered |
| `chv-agent-runtime-ch::core_runtime_test::create_vm_nfs_open_shapes_the_export_locator_options_and_direct` | Core-managed open sends the exact `/mnt/chv-shared/vol-nfs.img` locator and the four options, `direct: true`, `read_only: false` |
| `chv-agent-runtime-ch::core_runtime_test::create_vm_non_nfs_open_keeps_the_historical_locator_and_options` | non-`nfs` opens keep the VM-dir locator, size/seed options only, and buffered I/O |
| `chv-agent-runtime-ch::core_runtime_test::create_vm_refuses_an_nfs_identity_on_a_non_nfs_class_before_any_open` | an identity on any other class is refused before any open, matching the legacy rule |
| `chv-agent-core::resources::tests::nfs_read_only_open_through_the_core_seam_is_refused_before_any_grant_or_stord_call` | the Core seam refuses a read-only `nfs` disk with `NFS_READ_ONLY_UNSUPPORTED:` with zero CP acquisitions and no stord contact |
| `cellhv-nodecache-migration::tests::disk_nfs_identity_and_direct_translate_and_absent_stays_absent` | the legacy-cache import carries the identity/direct instead of rejecting or dropping them |

## 2f. Legacy declared image type (#961)

The legacy create and reconcile disk-config builders used to write
`image_type: None`, so a declared qcow2 `nfs` volume was opened by stord as
qcow2 but handed to Cloud Hypervisor as `Raw` by extension inference on the
always-`.img` locator. `DiskSpec::declared_image_type` now reads the validated
`nfs.image_type` block and both builders carry it into `VmDiskConfig`; a disk
without an `nfs` block stays `None` so local/lvm autodetect is unchanged. The
accept set is the shared
`chv_hypervisor_api::resources::normalize_declared_image_type` (case-sensitive
`raw`/`qcow2`), also used by the Core-managed runtime's declared-type check.

| Test | Proves |
|---|---|
| `chv-agent-core::spec::tests::declared_image_type_is_read_from_the_nfs_block_only` | no `nfs` block is `None`; `raw`/`qcow2` pass; `vmdk`/`QCOW2`/`Raw`/empty are `InvalidArgument` on `nfs.image_type` |
| `chv-agent-core::agent_server::tests::create_vm_threads_the_nfs_export_identity_into_locator_options` | a declared raw type reaches the mock hypervisor's `VmDiskConfig` as well as stord's open options |
| `chv-agent-core::agent_server::tests::create_vm_nfs_qcow2_carries_declared_image_type_into_vm_config` | a declared qcow2 type reaches stord's options and `VmDiskConfig` as `qcow2` |
| `chv-agent-core::agent_server::tests::create_vm_without_declared_image_type_keeps_none_in_vm_config` | an undeclared local disk keeps `None` (autodetect) |
| `chv-agent-core::reconcile::tests::prepare_vm_threads_disk_direct_flag_to_hypervisor_config` | a reconcile re-attach carries `raw` and `qcow2` per cached volume into `VmDiskConfig` |

Disclosures:

- This fix is **preventive**. It does not repair a volume that a pre-fix agent
  already opened raw; an already-corrupted image needs guest-level recovery.
- Mixed-fleet: an old agent keeps the bug until it is upgraded. The control
  plane cannot compensate from its side.
- stord still materialises a raw file for a missing path. A declared `qcow2`
  volume without a pre-existing qcow2 file therefore now fails loudly at the
  Cloud Hypervisor open instead of silently booting a raw file. This lane makes
  no qcow2 snapshot/clone claim and does not change the (undispatchable)
  `AddDisk` surface.

## Lease authority (E07.3/E07.4)

**Scope of this slice.** The control-plane database is now the durable
single-writer arbiter (D-CL1). `volume_lease` (migration
`0082_volume_lease.sql`) stores one row per committed grant; a partial unique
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
| `fenced`/`suspect` | Acquire/Renew/Release/Activate | — | refused (`NFS_LEASE_FENCED`/`NFS_LEASE_SUSPECT`); no automatic transition |
| `fenced`/`suspect` | admin force-release | observed holder + epoch, `confirm="force-release"`, re-typed holder (and `suspect` `violation_reason` echo), non-empty reason | row marked released with `operator-force-release` evidence + audit row; healthy `held`/handoff row refused `NFS_FORCE_RELEASE_REFUSED` |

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

### Export witness (E07.3)

**What it is.** `stord` now writes the fence witness
`<mount_path>/.chv/leases/<volume_id>.lease` for class `nfs`. It is **not an
arbiter**: the CP `volume_lease` row is (D-CL1). The witness exists only to
detect that a host is running with a stale view of authority and to leave
forensic evidence. There is deliberately no "assume ownership when the record
is missing/unreadable" arm. All filesystem work runs on a blocking thread.

**Surface.** Additive only: `OpenVolumeRequest` gains
`VolumeLeaseGrant lease = 5` (`lease_epoch`, `lease_holder_node_id`,
`lease_operation_id`, `lease_expires_unix_ms`), and `StorageService` gains
`ReleaseVolumeLease(ReleaseVolumeLeaseRequest) returns (Result)`. There is no
activate RPC — activation stays CP-internal for the E09 orchestrator.
`CloseVolume` is unchanged and **never** releases authority; `ReleaseVolumeLease`
is the explicit detach/destroy-step call.

**Location and record.** The witness directory is derived only through
`chv-stord-backends::local::nfs_lease_directory`, which runs the full
`NfsLocatorSpec::parse` contract and returns the normalized `fsid`; paths are
not re-parsed in stord. The record is JSON with stable fields `volume_id`,
`owner_node`, `epoch`, `state` (`held|released`), `operation_id`,
`export_fsid`, `acquired_unix_ms`, `expires_unix_ms`. Unknown JSON fields are
ignored (forward compatible); a missing field, unknown state, corrupt JSON, an
oversize file (cap 4 KiB) or an I/O error is `NFS_LEASE_UNAVAILABLE`
(`BackendUnavailable`) — never "free". Writes are temp file + `fsync` +
`rename` + directory `fsync`; the directory is mode 0700 and the record 0600.
A symlinked `.chv`, `.chv/leases` or record, or a canonical path outside the
mount, is refused.

#### Acquire state table (`OpenVolume` for class `nfs`, after the CP commit)

| Existing witness | Granted epoch `E` | Result |
|---|---|---|
| absent | `E` | write `held(E)` |
| `held(E')`, `E' > E` | `E` | `NFS_LEASE_FENCED` (`StaleGeneration`), witness unchanged |
| `held(E)`, same holder **and** operation id | `E` | idempotent success, recorded expiry refreshed |
| `held(E)`, different holder **or** operation id | `E` | `NFS_LEASE_STALE` (`StaleGeneration`) |
| `held(E')`, `E' < E` | `E` | overwrite with `held(E)` |
| `released(E')`, `E' < E` | `E` | overwrite with `held(E)` |
| `released(E')`, `E' > E` | `E` | `NFS_LEASE_FENCED` |
| `released(E)` | `E` | `NFS_LEASE_STALE` (an epoch is never reused) |
| any, `export_fsid` differs from the locator | any | `NFS_EXPORT_IDENTITY_MISMATCH` (`Conflict`) |
| unreadable / invalid / oversize / unknown state | any | `NFS_LEASE_UNAVAILABLE` (`BackendUnavailable`) |

#### Release state table (`ReleaseVolumeLease`)

| Existing witness | Release `(holder, E)` | Result |
|---|---|---|
| absent | any | success (idempotent) |
| `held(E)` / `released(E)`, same holder | `E` | rewrite `released(E)`; file retained; replay success |
| `held(E)`, different holder | `E` | `NFS_LEASE_STALE`; nothing rewritten |
| `released(E)`, different holder | `E` | `NFS_LEASE_STALE` |
| witness epoch `>` `E` | `E` | `NFS_LEASE_FENCED` |
| witness epoch `<` `E` | `E` | `NFS_LEASE_STALE` (the file never recorded `E`) |

Releases never delete the record, so the next epoch comparison still sees it.

#### Handler refusals

`OpenVolume` for `nfs` acquires the witness **before** the backend opens or
creates anything. A missing grant, `lease_epoch == 0`, or an empty holder is
`NFS_LEASE_FENCED` (`StaleGeneration`, "no lease grant presented") and creates
no volume file and no witness. An empty operation id is `NFS_LEASE_INVALID`
(`InvalidArgument`). `ReleaseVolumeLease` requires class `nfs`, a non-empty
holder and a positive epoch; non-`nfs` classes ignore the grant fields on open
(unchanged behavior) and are refused on release. Witness errors map through
`to_proto_result()` unchanged.

Proved by:

| Test | Proves |
|---|---|
| `chv-stord-core::lease_witness::tests::absent_record_acquires_held_at_the_granted_epoch` | absent → `held(E)` |
| `chv-stord-core::lease_witness::tests::higher_witness_epoch_is_fenced` | higher epoch → fenced, unchanged |
| `chv-stord-core::lease_witness::tests::equal_epoch_same_holder_and_operation_is_idempotent` | replay is idempotent |
| `chv-stord-core::lease_witness::tests::equal_epoch_different_holder_is_stale` / `equal_epoch_same_holder_different_operation_is_stale` | one epoch is never shared |
| `chv-stord-core::lease_witness::tests::lower_witness_epoch_is_overwritten_by_the_newer_grant` | lower epoch → overwrite |
| `chv-stord-core::lease_witness::tests::released_at_a_lower_epoch_is_overwritten` / `released_at_a_higher_epoch_is_fenced` / `released_at_the_same_epoch_is_stale_and_the_epoch_is_not_reused` | released-state comparisons |
| `chv-stord-core::lease_witness::tests::corrupt_record_is_unavailable_and_never_free` / `unknown_state_is_unavailable` / `oversize_record_is_unavailable` | unreadable is unavailable, never free |
| `chv-stord-core::lease_witness::tests::unknown_fields_are_ignored_for_forward_compatibility` | forward-compatible parse |
| `chv-stord-core::lease_witness::tests::fsid_mismatch_is_an_identity_mismatch` | export identity fence |
| `chv-stord-core::lease_witness::tests::release_of_a_missing_record_succeeds` | release idempotency |
| `chv-stord-core::lease_witness::tests::release_by_the_owner_marks_released_without_deleting_the_file` / `release_replay_is_idempotent` | owner release + replay, file retained |
| `chv-stord-core::lease_witness::tests::release_with_a_higher_witness_epoch_is_fenced` / `release_of_another_nodes_epoch_is_stale` | release fences |
| `chv-stord-core::lease_witness::tests::symlinked_chv_directory_is_refused` / `symlinked_witness_record_is_refused` | symlink refusal (no write through the link) |
| `chv-stord-core::lease_witness::tests::unsafe_volume_id_is_refused_before_touching_the_export` | volume id is one safe component |
| `chv-stord-core::lease_witness::tests::witness_directories_and_record_are_privately_permissioned` | 0700 dirs, 0600 record |
| `chv-stord-core::lease_witness::tests::resolve_requires_the_nfs_locator_contract` | witness path uses the validated locator |
| `chv-stord-backends::local::tests::nfs_lease_directory_reuses_the_validated_locator_contract` | directory + normalized fsid from one parse |
| `chv-stord-core::handlers::tests::nfs_open_without_a_grant_is_refused_before_creating_anything` | no grant → fenced, no file, no witness, backend not opened |
| `chv-stord-core::handlers::tests::nfs_open_with_a_grant_writes_the_witness_then_opens` | witness written before open |
| `chv-stord-core::handlers::tests::nfs_open_at_a_lower_epoch_is_fenced_and_does_not_reopen` | second open below the witness epoch is fenced |
| `chv-stord-core::handlers::tests::release_volume_lease_marks_the_witness_released_and_is_idempotent` | handler release + replay |
| `chv-stord-core::handlers::tests::release_volume_lease_refuses_another_nodes_epoch` | no cross-node release |
| `chv-stord-core::handlers::tests::non_nfs_open_still_works_without_the_new_fields` | non-`nfs` classes ignore the grant |

### Agent acquire/release (E07.3)

**Acquire before every class-`nfs` open.** `chv-agent-core::volume_lease_client`
is the agent's client for the CP authority. It reuses the existing
`ControlPlaneClient` mTLS/address construction, and its client surface is
limited to `AcquireVolumeLease(Write)`, `RenewVolumeLease`,
`ReleaseVolumeLease`, and `GetVolumeLease` (the wired paths use acquire,
renew, and release); there is no activation RPC. The production authority
connects lazily from the persisted CP address + TLS paths, so a control plane
that is down at agent boot makes `nfs` opens fail closed instead of failing
startup.

Every open site acquires the grant **before** stord is contacted:

| Site | Path |
|---|---|
| `agent_server.rs::open_and_attach_volume` | legacy standalone attach |
| `agent_server.rs::create_vm` (legacy branch) | VM create disks |
| `agent_server.rs::create_volume` | standalone create/open |
| `reconcile.rs::prepare_vm_resources` | legacy reconcile create/recover/recreate |
| `reconcile.rs` volume re-attach | legacy restart re-attach |
| `resources.rs::AgentResourceController::open_volume` | Core-managed and core-native `HostResourceController` |

The core-native composition builds the same manager in
`cmd/chv-agent::start_core_native` and passes it through
`AgentResourceController::with_volume_leases` before the controller becomes
the Core runtime's resource seam. In that mode there is no `VmRuntime`, so the
renewal worker pauses through `AdapterLeasePauser`, which calls the same
`CloudHypervisorAdapter` instance the Core runtime uses.

The `VolumeLeaseGrant` passed to stord is exactly the committed CP lease:
`lease_epoch`, holder = this node's authoritative identity (the configured
node id, or the Core-generated host id in core-native), `lease_operation_id`,
and
`lease_expires_unix_ms`. A refusal (`NFS_LEASE_HELD`, `NFS_LEASE_STALE`,
`NFS_LEASE_FENCED`, `NFS_LEASE_INVALID`, …) or an unreachable CP returns an
error, so no `OpenVolume`/create RPC happens. There is deliberately no
"no lease" fallback. Every non-`nfs` class still sends `lease: None` and never
contacts the CP, keeping those requests byte-identical to the pre-E07 shape.
A `read_only` `nfs` disk is not a shared-reader mode in v1: it is refused
`NFS_READ_ONLY_UNSUPPORTED` (`InvalidArgument`, no retry) at CP dispatch and
again in the agent before any grant is acquired, so a reader can never take
(or fence) the writer's lease. Read-only non-`nfs` disks are unchanged.

**Epoch hint.** The committed `(node, epoch, operation, expiry, class,
locator)` is persisted in `NodeCache::volume_leases` (serde-defaulted, no
secret). It lets a release after an agent restart present the committed epoch
instead of inventing one, and it carries the validated locator needed to
release the stord witness. An old `cache.json` without the field still loads;
the field is accepted and ignored by `cellhv-nodecache-migration`.

Core-native deliberately does **not** persist hints into `config.cache_path`:
a live NodeCache there trips the native-only activation fence
(`StartupError::LegacyCachePresent` / `ActivationProvenance::
live_cache_present`) on the next boot. It uses the dedicated sibling
`<cache_path>.lease-hints.json` (for a cache path `node-cache.json`, the file
is `node-cache.lease-hints.json`). Only `VolumeLeaseManager` writes that file,
through `NodeCache::save`'s ordered temp-write + rename. Ordering is explicit:
`StartupTransaction::activate_native_only` returns only after
`PendingActivatedStore::finish` releases the NodeCache transaction/authority
lock, and core-native loads the hint file and constructs the manager only
after that call returns. The lease holder is the Core store's host identity
(including an activation-generated id when `node_id` is unset), not the
NodeCache bootstrap default. Core-native also rebuilds the in-memory
VM/attachment projection from the Core store (never persisted) so the renewal
worker can find the VMs attached to a leased volume. A missing hint file is
normal; an unreadable one is logged and treated as no known hints.

**New grant vs same-epoch re-entry.** A committed grant that goes from no local
open to the first open persists its hint; if that write fails the grant is
rolled back and the open refused, because a restart could otherwise not find
the epoch to release. A same-epoch re-entry creates no new authority: it
compares the refreshed hint with the persisted one, and if the new hint cannot
be written it restores the previous in-memory hint and fails only that re-open.
That failed attempt never releases the shared CP row, removes the hint, or
increments `live_opens`; a successful re-entry does increment it (and the
matching close decrements it), which is the accounting model that protects a
newer same-epoch open from an older close.

**Release after the handle closes.** The manager separates two pieces of local
state per `(volume, epoch)`: confirmed **live opens** and a **pending-release**
flag. Every authorized open increments `live_opens`; only a release whose open
close was confirmed decrements it. While any live open remains, nothing is
released. When the last live open closes the count reaches zero and the agent
releases the CP row first (it is the arbiter), then the stord export witness,
then removes the hint epoch-conditionally. A same-epoch re-entry adds a live
open without creating new authority, so an older same-epoch close cannot tear
down a grant a newer local open still relies on; an open at a new epoch while
one is active is still refused.

A CP release failure does **not** stay in `live_opens`: the last close leaves
it at zero, sets `release_pending`, and keeps the cached hint and epoch. The
next last close, a strictly newer grant (best-effort cleanup of the old epoch),
or the renewal supervisor for an orphaned pending release retries the
idempotent, epoch-checked release. A same-epoch re-entry while
`release_pending` is set raises `live_opens` but **does not clear**
`release_pending`, so its close must attempt the release again. A missing CP
claim is success. A stale/fenced CP release, an unreachable CP, or a witness
failure is logged at `warn`. Authority loss never blocks a stop/delete. A grant
acquired for an open that then fails (stord refuses the open or the attach, and
the best-effort close succeeds) is released on the same terms; if the close
itself fails the lease is kept, because the session may still hold the export.
Reasons in this slice: `vm_stop` (standalone detach), `vm_delete` (VM
delete/cleanup and Core `close_volume`/detached-session close), `volume_delete`
(standalone destroy), `reconcile_repair` (a stale cached session that reconcile
closed before re-opening), `create_provisioning_repair` (a create retry that
closed the previous attempt's leftover provisioning session before releasing),
plus `pending_release_retry` and `pending_release_superseded` for unresolved
authority.

**Prepared-create unwind (legacy and reconcile).** The legacy
`agent_server::create_vm` path, reconcile create/recover/recreate
(`prepare_vm_resources`) and the reconcile volume re-attach record what they
opened in `PreparedVolumes` and reverse it through `PreparedVolumes::unwind`
when a later step fails: a refused/later disk grant, a later disk's open
failure, a NIC attach or nwd-connect failure, a vsock failure, or the runtime
`create_vm` itself. Unwind detaches the NICs and volumes this path attached,
closes each session, removes only the cache handles it inserted, and releases
the CP lease **only after a confirmed close**. A failed close keeps both the
cached handle and the lease hint, so a later cleanup or re-attach can retry; a
failed open has no session, so its committed grant is released directly.
`commit()` runs once the runtime owns the VM. `reconcile_volumes` uses the same
path for a failed re-attach, which fixes the previous
release-without-confirmed-close behavior; a pre-existing cached handle is left
in place so the next tick retries.

**Preflight split.** `agent_server::create_vm` and
`reconcile::prepare_vm_resources` validate every disk's safe id, class locator
and export identity/options via `spec::preflight_disk_opens` before opening the
first disk. A later disk that cannot open therefore leaves no earlier stord
session or CP grant behind, rather than relying on unwind after the first open.

**Core-native create unwind.** The Core runtime does not use `PreparedVolumes`.
It records `opened_volumes`/`attached_nic_ids` and calls
`teardown_partial_create` when a volume open/attach, NIC attach or the adapter
create fails — and now also when vsock-device preparation fails, which
previously bypassed teardown through `?` after storage/NIC prep. Teardown
detaches NICs, detaches and closes each attached volume in reverse, then
removes the VM directory; the resource seam releases the lease only after the
close succeeds.

**Cancellation.** Dropping an uncommitted `PreparedVolumes` guard (a client
disconnect or a dropped request future) schedules the same cleanup on the
current Tokio runtime, reconnecting stord/nwd from owned socket paths and using
the same detach → close → release order and per-epoch live-open rule. With no
runtime available it logs at `warn` and leaves the durable hint (and any
session) for startup/reconcile. An explicit unwind already in progress is not
restarted by `Drop`.

**Refusals at the start of an open.** A committed grant whose hint cannot be
persisted is rolled back and the open is refused with
`NFS_LEASE_HINT_UNPERSISTED:` (so an agent restart cannot lose the epoch). A
same-epoch re-entry instead restores the previous hint and fails only that
re-open, never releasing the live grant. A second open of the same volume at a
*new* epoch while another open is in flight is refused with the agent-local
`LeaseRefused` code `NFS_LEASE_CONCURRENT_OPEN` after rolling its grant back. A
re-entry at the same committed epoch is the same idempotent stord session
(reconcile re-attach/recovery) and increments the local live-open count without
creating authority. Open exclusivity remains derived from the CP row and the
epoch, never from a lock.
**Destroy gate (contract §4 rule 10).** Volume destroy is gated on the live CP
lease at three points. The BFF accept route reads `volume_lease` inside its
`BEGIN IMMEDIATE` tombstone transaction: an unexpired `held` row refuses with
`NFS_LEASE_HELD` naming the holder/epoch/state and the stop-or-detach
remediation; `fenced`/`suspect`/handoff rows refuse regardless of expiry
(operator reconciliation); an expired `held` row clears and logs the reliance.
The orchestrator re-reads the same row immediately before the `DeleteVolume`
dispatch and returns a retryable `LeaseRefused`; that re-check is defense in
depth against a policy regression or a pre-tombstone row, not a reachable
acquire window (the accept transaction's tombstone plus the store's
`ensure_not_deleting` already refuse a post-accept grant). The agent closes its
cached session and sweeps unattached sessions, then releases its own claim; it
destroys only after confirming all three conditions: the CP accepted the
release, no local live open remains, and no cached lease hint survives. When any
condition is unconfirmed it aborts before `destroy_volume` with a retryable
`NFS_LEASE_RELEASE_UNCONFIRMED`/`UNAVAILABLE` naming the volume. Attach
acquires the write lease before opening the volume and detach closes then
releases that same epoch, so a conflicting live writer is refused before the
volume is opened; the holder's renewal pause/stop path still bounds an expired
or partitioned writer (D-CL1). These gates are unit/integration-tested only; no
multi-host lab run was made for this review wave.

Residual, stated honestly: the CP sees a cross-host live session only through
`volume_lease`. A holder that keeps renewing blocks destroy until it stops and
releases (or an operator fences it); a holder that is unreachable stops
renewing, so its row expires after the 30 s TTL and rule 10 then permits the
destroy even though that host could in principle still be writing. That is the
expiry-is-not-authority boundary D-CL1 records; the protection against a
still-running stale writer is the holder's own renewal/pause/stop path, not this
gate.

| Situation | class `nfs` | every other class |
|---|---|---|
| CP grants write | acquire commits; open carries the exact grant | no CP call; `lease: None` |
| CP refuses (held/stale/fenced/invalid) | no open; `NFS_LEASE_*` preserved in the status | unchanged |
| CP unreachable | no open; retryable `UNAVAILABLE` | unchanged |
| lease authority not configured | no open (fail closed) | unchanged |
| `read_only` disk | `NFS_READ_ONLY_UNSUPPORTED` before acquire; no open | unchanged (no lease involved) |
| open fails / attach fails and closes | CP release → witness release | no-op (no hint) |
| stord close fails | lease kept (the session may still hold the export) | unchanged |
| a later legacy/reconcile prepare step fails (later grant refusal or open, NIC attach, nwd connect, vsock, runtime create) | the prepared opens are detached/closed and released only after a confirmed close; a failed close keeps the hint | no-op (no hint) |
| a Core create step fails before the adapter owns the VM (volume/NIC, vsock preparation, adapter create) | `teardown_partial_create` detaches/closes; the resource seam releases only after the close succeeds | unchanged |
| a prepare future is dropped before commit | the guard schedules the same detach/close/release cleanup; no runtime leaves the durable hint and session for startup/reconcile | unchanged |
| lease hint cannot be persisted on the first open | grant rolled back if possible, open refused `NFS_LEASE_HINT_UNPERSISTED`; a failed rollback keeps the in-memory hint | no-op (no hint) |
| lease hint cannot be persisted on a same-epoch re-entry | previous hint restored, only that re-open refused; the live grant and first open are untouched | no-op (no hint) |
| a second open is requested while one is active | same epoch: re-entry, `live_opens` +1; new epoch: refused `NFS_LEASE_CONCURRENT_OPEN`, grant rolled back | unchanged |
| a same-epoch open closes | decrements `live_opens`; only the last confirmed close releases CP → witness | no-op (no hint) |
| the last confirmed close's CP release fails | `live_opens = 0`, `release_pending = true`, hint/epoch retained; next last close, newer grant or renewal supervisor retries | no-op (no hint) |
| a same-epoch re-open arrives with a pending release | `live_opens` +1, `release_pending` stays; the next last close retries release | no-op (no hint) |
| handle closes / volume detaches | CP release → witness release | no-op (no hint) |
| no live CP claim at release | success | no-op |
| stale/fenced release | `warn`, hint kept, caller continues | no-op |

Proved by:

| Test | Proves |
|---|---|
| `chv-agent-core::volume_lease_client::tests::acquire_success_returns_the_exact_committed_grant_and_persists_it` | exact grant fields + persisted hint |
| `chv-agent-core::volume_lease_client::tests::non_nfs_open_never_contacts_the_cp_and_carries_no_lease` | non-`nfs` skips the CP |
| `chv-agent-core::volume_lease_client::tests::acquire_refusal_preserves_the_cp_code_and_persists_nothing` | refusal keeps `NFS_LEASE_*`, persists nothing |
| `chv-agent-core::volume_lease_client::tests::unreachable_cp_refuses_the_nfs_grant` | unreachable CP fails closed |
| `chv-agent-core::volume_lease_client::tests::release_uses_the_cached_epoch_then_releases_the_witness` | CP-first release, witness second, cached epoch |
| `chv-agent-core::volume_lease_client::tests::release_without_a_live_cp_lease_is_success` | no cached hint is success |
| `chv-agent-core::volume_lease_client::tests::release_when_the_cp_row_is_already_gone_is_success` | `NotFound` release is success; hint cleared, witness released |
| `chv-agent-core::volume_lease_client::tests::stale_release_keeps_the_hint_and_does_not_touch_the_witness` | stale keeps the hint; witness untouched |
| `chv-agent-core::volume_lease_client::tests::witness_failure_after_cp_release_does_not_restore_authority` | witness failure is forensic only |
| `chv-agent-core::cache::tests::old_cache_without_volume_leases_still_loads_and_a_new_one_roundtrips` | additive cache field |
| `cellhv-nodecache-migration::tests::e07_lease_hints_are_accepted_and_ignored_by_the_migration` | the Core import accepts the additive hints without rejecting the cache |
| `chv-agent-core::agent_server::tests::create_volume_nfs_open_carries_the_exact_committed_grant` | agent acquires before open and threads the grant |
| `chv-agent-core::agent_server::tests::create_volume_nfs_refusal_never_reaches_stord` | `NFS_LEASE_HELD` → no stord open |
| `chv-agent-core::agent_server::tests::create_volume_nfs_with_an_unreachable_cp_never_reaches_stord` | CP down → no stord open |
| `chv-agent-core::agent_server::tests::create_volume_non_nfs_open_carries_no_lease` | non-`nfs` open is `lease: None`, zero CP calls |
| `chv-agent-core::resources::tests::nfs_open_without_a_lease_manager_is_refused_before_any_stord_call` | the Core resource seam fails class `nfs` closed with `ControlPlaneUnavailable` and no stord call when no manager is configured |
| `chv-agent-core::resources::tests::nfs_open_with_a_manager_acquires_and_sends_the_exact_grant` | the Core resource seam acquires before opening, sends epoch/holder/operation exactly, and persists the hint |
| `chv-agent::tests::core_native_resources_supplies_a_volume_lease_manager` | core-native passes a manager to the resource seam and uses a sibling hint file without creating the fenced `cache.json` |
| `chv-agent::tests::core_native_loads_persisted_lease_hints_from_the_dedicated_file` | a core-native restart restores committed hints from the dedicated file |
| `chv-agent::tests::core_native_cache_projects_core_attachments_for_self_pause` | core-native seeds the in-memory VM/attachment projection so renewal can find a volume's VM |
| `chv-agent-core::agent_server::tests::delete_vm_with_a_stale_lease_release_keeps_the_hint_and_succeeds` | stale release does not block delete; hint retained |
| `chv-webui-bff::volume_delete_route::rejects_delete_under_an_unexpired_held_lease` | accept refuses `NFS_LEASE_HELD` with holder/epoch/state and remediation; zero journaling |
| `chv-webui-bff::volume_delete_route::allows_delete_under_an_expired_held_lease` | an expired `held` row clears per rule 10 |
| `chv-webui-bff::volume_delete_route::allows_delete_when_the_live_lease_was_released` | a released row is history, not authority |
| `chv-webui-bff::volume_delete_route::rejects_delete_under_fenced_or_suspect_leases_even_when_expired` | `fenced`/`suspect` need operator reconciliation; expiry does not clear them |
| `chv-webui-bff::volume_delete_route::rejects_delete_under_a_handoff_in_flight` | a prepared handoff refuses the destroy |
| `chv-webui-bff::volume_delete_route::allows_delete_of_a_volume_attached_to_a_deleting_vm` | a deleting VM observed `Stopped` is detached |
| `chv-webui-bff::volume_delete_route::rejects_delete_of_a_deleting_vms_volume_until_it_is_observed_non_executing` | a deleting VM observed `Running`/`Paused`/`Created`/`Unknown`, or with no observation, stays attached (fail closed) |
| `chv-controlplane-service::orchestrator::tests::delete_volume_dispatch_refuses_a_live_lease_before_the_agent` | dispatch re-check refuses a live lease as a retryable `NFS_LEASE_HELD`; no agent RPC |
| `chv-agent-core::agent_server::tests::delete_volume_refuses_destroy_when_the_lease_release_is_unconfirmed` | an unconfirmed release aborts before `destroy_volume`; retryable `NFS_LEASE_*` names the volume |
| `chv-agent-core::agent_server::tests::delete_volume_destroys_after_a_confirmed_lease_release` | a confirmed release lets the destroy run and removes the hint |
| `chv-agent-core::agent_server::tests::delete_volume_refuses_destroy_while_a_same_epoch_local_live_open_remains` | a best-effort `release()` that leaves another same-epoch live open aborts with `NFS_LEASE_RELEASE_UNCONFIRMED` and never destroys |
| `chv-agent-core::agent_server::tests::delete_volume_destroys_after_the_last_local_live_open_closes` | the last local live close confirms the release, clears the hint, and lets the destroy run once |
| `chv-controlplane-service::orchestrator::tests::build_agent_vm_spec_refuses_read_only_nfs_disk` | a read-only `nfs` disk is refused before the nfs-facts fetch and names the volume |
| `chv-agent-core::volume_lease_client::tests::read_only_nfs_open_is_refused_without_acquiring` | the agent refuses a read-only `nfs` grant without contacting the CP; read-only non-`nfs` is unaffected |
| `chv-agent-core::agent_server::tests::create_vm_refuses_a_read_only_nfs_disk_before_acquiring_or_opening` | the create seam refuses before any acquire or stord open |
| `chv-agent-core::agent_server::tests::create_vm_threads_the_nfs_export_identity_into_locator_options` / `create_volume_threads_the_nfs_export_identity_into_locator_options` | successful `nfs` create/attach under a manager still carries the export identity |
| `chv-agent-core::reconcile::tests::reconcile_volumes_reattach_forwards_the_nfs_export_identity` / `prepare_vm_threads_disk_direct_flag_to_hypervisor_config` | reconcile open sites acquire before opening |
| `chv-agent-core::volume_lease_client::tests::hint_persist_failure_rolls_back_the_grant_and_refuses_the_open` | an unpersistable hint refuses the open and rolls the grant back |
| `chv-agent-core::volume_lease_client::tests::hint_persist_failure_with_a_failed_rollback_keeps_the_cleanup_hint` | a failed rollback keeps the in-memory hint as the cleanup record |
| `chv-agent-core::agent_server::tests::create_volume_nfs_with_an_unpersistable_hint_never_reaches_stord` | the create seam honours the same refusal before any stord open |
| `chv-agent-core::volume_lease_client::tests::second_open_at_a_new_epoch_is_refused_and_the_new_grant_rolled_back` | concurrent opens at different epochs are refused and rolled back |
| `chv-agent-core::volume_lease_client::tests::reentry_at_the_same_epoch_is_the_same_open` | same-epoch re-entry (reconcile re-attach/recovery) is allowed |
| `chv-agent-core::volume_lease_client::tests::release_of_an_older_epoch_cannot_remove_the_newer_grant` | per-volume serialization + epoch-conditional hint removal |
| `chv-agent-core::volume_lease_client::tests::same_epoch_reentry_keeps_authority_until_the_second_close` | an older same-epoch close decrements only; the CP row/witness survive until the last confirmed close |
| `chv-agent-core::volume_lease_client::tests::same_epoch_reentry_hint_persist_failure_keeps_the_first_open` | an unpersistable re-entry hint restores the previous hint, fails only that re-open, and never releases the live grant |
| `chv-agent-core::volume_lease_client::tests::failed_release_then_same_epoch_reopen_releases_on_the_new_close` | a failed release is pending, not a live open; a same-epoch re-open then its close performs exactly one CP release and removes the hint and witness (no manual retry) |
| `chv-agent-core::volume_lease_client::tests::same_epoch_reentry_during_a_pending_release_keeps_the_pending_release` | re-entry raises `live_opens` but leaves `release_pending` set; intermediate closes only decrement and the last close retries the release |
| `chv-agent-core::volume_lease_client::tests::pending_release_then_a_different_epoch_grant_transitions_to_the_new_epoch` | a pending release is retried best-effort, the old witness is cleaned up, and a strictly newer grant still installs cleanly |
| `chv-agent-core::volume_lease_client::tests::failed_acquire_for_a_fresh_volume_reclaims_the_transition_lock` | a refused fresh grant leaves no per-volume transition-lock entry |
| `chv-agent-core::volume_lease_client::tests::per_volume_lock_entries_are_reclaimed_after_the_last_release` | the per-volume transition lock entry is reclaimed after the last release |
| `chv-agent-core::volume_lease_client::tests::a_per_volume_lock_with_a_waiter_is_not_reclaimed` | reclamation never removes a lock another task still references |
| `chv-agent-core::reconcile::tests::prepare_vm_preflights_every_disk_before_opening_any` | a later disk's invalid export identity is refused before the first disk is opened; no handle/lease exists |
| `chv-agent-core::reconcile::tests::dropping_a_prepared_volumes_guard_closes_and_releases` | dropping an uncommitted guard (cancellation) detaches, closes, then releases; cache handle/hint cleared |
| `chv-agent-core::reconcile::tests::dropping_a_prepared_volumes_guard_keeps_the_hint_when_close_fails` | a cancellation cleanup that cannot confirm the close keeps the durable hint |
| `chv-agent-runtime-ch::core_runtime_test::create_vm_vsock_preparation_failure_unwinds_prepared_resources` | a Core vsock-preparation failure after storage/NIC prep runs `teardown_partial_create` and removes the VM dir |
| `chv-agent-core::reconcile::tests::prepare_vm_unwinds_opened_volumes_when_a_later_open_fails` | a later disk's failed open detaches/closes/releases the earlier disk |
| `chv-agent-core::reconcile::tests::prepare_vm_unwinds_volumes_and_leases_when_a_nic_attach_fails` | a NIC failure unwinds the volumes already attached |
| `chv-agent-core::reconcile::tests::reconcile_create_failure_unwinds_the_prepared_volumes_and_nic` | a runtime create failure unwinds volumes, NIC, cache handles and the attachment row |
| `chv-agent-core::reconcile::tests::reconcile_reattach_keeps_the_lease_when_the_close_fails` | an unconfirmed re-attach close keeps the lease hint and cached handles |
| `chv-agent-core::reconcile::tests::reconcile_reattach_releases_the_lease_after_a_confirmed_close` | a confirmed close still releases authority |
| `chv-agent-core::agent_server::tests::create_vm_unwinds_the_first_disk_when_a_later_open_fails` | legacy create: a later disk's failed open unwinds the first disk; both grants released |
| `chv-agent-core::agent_server::tests::create_vm_unwinds_opened_disks_when_a_nic_attach_fails` | legacy create: a NIC failure closes/detaches the opened disks |
| `chv-agent-core::agent_server::tests::create_vm_unwinds_prepared_resources_when_the_runtime_create_fails` | legacy create: a runtime create failure detaches the NIC, closes the disk and releases its lease |

### Agent renewal and self-pause (E07.3)

**Cadence and TTL.** The agent renews every cached class-`nfs`
`LeaseRecordHint` every `LEASE_RENEW_INTERVAL` = 10 s, i.e. **TTL/3** for the
D-CL1 **30 s** TTL (`LEASE_TTL_MS`). Renewal calls `RenewVolumeLease` with this
node's id and the committed epoch and preserves the exact `NFS_LEASE_*` code on
refusal, as acquire does. A successful renewal replaces the cached
`expires_unix_ms` and persists the updated hint; the epoch never changes on
renewal.

**Unknown vs definitive failure.** A CP `UNAVAILABLE`/transport error (or any
other non-authority-ending error) is *unknown*: the worker records the first
failure instant and keeps renewing. `NFS_LEASE_STALE`, `NFS_LEASE_FENCED`, and
`NFS_LEASE_SUSPECT` are definitive authority loss.

**Cancellation-safe tick state, asynchronous enforcement, and bounded RPCs.**
Each tick snapshots a volume's renewal state and writes it back only after that
volume's tick completes. The supervisor aborts a tick that exceeds
`LEASE_TICK_TIMEOUT` (5 s); an abort while renewing leaves the stored
`first_failure_unix_ms` and `lost` exactly as they were. The 30 s
`t_self_pause` is therefore measured across aborted ticks: a hung renewal
cannot reset the failure episode or postpone self-pause indefinitely. The other
volumes in the loop still renew after a failed volume.

Per-VM enforcement progress (confirmed paused/stopped, unfenced, and whether a
job is in flight) lives in a separate per-volume book owned by a dedicated
supervised enforcement worker, so an aborted tick cannot tear it down. The tick
only dispatches a job inside its 5 s budget; the 10 s pause + 10 s stop ladder
runs in the worker, and one volume's ladder does not block another's. A job
re-checks the cached epoch and the process's confirmed live-open epoch
immediately before acting on each VM, and again before the stop/report steps.
A renewal result is also discarded when the cached epoch changed while its RPC
was in flight (a release plus a new grant superseded it), instead of recording
a stale loss or pausing under the old epoch. A successful renewal ends the
episode once no job is in flight, so a later failure starts a fresh episode and
can pause again; an epoch change resets the book. A job that panics or is
aborted clears its in-flight marker through a drop guard and the supervisor
keeps running.

The agent's control-plane `connect()` is bounded by
`CONTROL_PLANE_CONNECT_TIMEOUT` (5 s) and the volume-lease `acquire`/`renew`/
`release`/`get` calls are bounded by a 4 s per-call deadline
(`LEASE_RPC_TIMEOUT`, including the lazy reconnect for the lease surface). The
deadline is shorter than the 5 s tick budget so a blackholed connection or a
hung RPC becomes a typed, retryable `ControlPlaneUnavailable` naming the
operation and volume instead of consuming the tick. Cancelling the call drops
its client mutex guard, so the next tick can retry. This scoping deliberately
does not add blanket timeouts to unrelated long-running RPCs.

**Orphaned pending release.** Before renewing a cached hint, the worker asks
the manager whether the volume has a confirmed live open. If the accounting
says `live_opens == 0` — a confirmed close whose CP release failed, or a grant
whose hint-persist rollback also failed — it retries the idempotent,
epoch-checked `release` instead of renewing. Renewing that hint would keep a
dead lease alive and block another node. A failed retry is logged and retried
on the next tick; it is never downgraded to renewal. A hint restored after a
restart gets reconstructed live-open authority at startup
(`VolumeLeaseManager::restore_open_authority`): for every local class-`nfs`
hint with an attachment in the rebuilt projection it records `live_opens =`
attached count, so the attached VM is enforced by the normal ladder even though
no in-process `grant_for_open` ran. A hint with no attachment (or no
accounting the startup restore could justify) is not released without a
confirmed close: it keeps being renewed, the safe direction, until reconcile
re-attaches or releases it. This does not change the renewal cadence, and the
self-pause path still never releases authority.

**Exact enforcement conditions.** The worker enforces every VM the cache
records as attached to the volume (`NodeCache::vm_attachments`) through the
local Cloud Hypervisor API when either:

1. renewal returns a definitive authority loss (`NFS_LEASE_STALE` /
   `NFS_LEASE_FENCED` / `NFS_LEASE_SUSPECT`), or
2. renewal has not succeeded for `>= LEASE_TTL_MS` (30 s) — `t_self_pause` —
   since the first failed attempt.

For each VM the ladder is: pause; if the pause is confirmed
(`Paused`/`AlreadyPaused`) the VM is fenced. A pause error, or no
confirmation within `LEASE_PAUSE_CONFIRM_TIMEOUT` (10 s), falls back to the
D-CL1 hard stop through the local Cloud Hypervisor API under the distinct
`lease-unfenced` operation id. This is **not** the user stop/delete path and
never releases the lease. A confirmed stop is fenced. If the stop also errors
or is unconfirmed within `LEASE_STOP_CONFIRM_TIMEOUT` (10 s), the worker marks
the VM unfenced, logs `NFS_WRITE_UNFENCED:`, and calls
`ReportVolumeLeaseViolation` with `kind = write_unfenced`. A report delivery
failure keeps the VM in the unfenced set and retries the ladder and the
idempotent report on the next tick. A VM confirmed paused/stopped in the
current episode is not touched again; a successful renewal ends the episode so
a later failure can enforce again. A volume with no attached VM enforces
nothing. Non-`nfs` volumes are never renewed. The path never deletes a VM,
never resumes one, and never transfers authority.

**Durable per-VM fence (round-2 review).** A confirmed pause, a confirmed stop,
or an unconfirmed pause+stop must survive the process and stop the automatic
lifecycle from undoing it. After each enforcement batch the worker records one
`NodeCache.lease_fenced_vms` entry per VM — `{ volume_id, epoch, action }` where
`action` is `paused`, `stopped`, or `unfenced` — and saves the cache once for
the batch. The entry is serde-defaulted, so an older cache loads with no
fences, and it survives an agent restart. Legacy `reconcile_vms` reads it on
**all three** automatic paths: the normal desired-Running start, the Failed-state
re-create (which would otherwise delete, re-create, and start the VM), and the
CREATE pass for a desired VM absent from the runtime. A fenced VM is skipped
with the stable `NFS_LEASE_FENCED_VM:` marker naming `vm`, `volume_id`, `epoch`,
and `action`. Clearing rules: only a successful explicit `StartVm` or
`RebootVm` (after verifying the current epoch against the CP row) clears the
entry (and persists the clear), and every delete path removes it with the VM
through `NodeCache::remove_vm_state`. A failed explicit start keeps it; an
explicit legacy `ResumeVm` is epoch-gated but never clears it; reconcile,
renewal, recovery, and attach never clear it. The Core-managed and
core-native executor consults the map through
`chv_agent_core::CacheLeaseFenceOracle` and admits only the operation-scoped
authorization the verified handler persisted (`NFS_LEASE_FENCED_VM` refusal
before the hypervisor call); an enforcement rewrite of the fence invalidates a
stale authorization.

**Markers.** Every pause/stop enforcement action logs at `warn` with the stable
`NFS_LEASE_SELF_PAUSED:` marker plus `volume_id`, `epoch`, `vm`, `reason`, and
the failure detail. The final "neither pause nor stop confirmed" path logs the
stable literal `NFS_WRITE_UNFENCED:` marker (also carried in the `marker`
field). A reconcile skip caused by a durable fence logs the stable
`NFS_LEASE_FENCED_VM:` marker with the fence's volume, epoch, and action.
`reason` is `authority_lost` or `renewal_failed`.

**What is deliberately not done.**

- **No release on self-pause.** The node may still have the disk open, so the
  cached hint and CP row are kept; the lease is never handed to another node
  by the enforcement path. The separate orphaned-pending-release retry only
  runs when `live_opens == 0` (a confirmed close already happened) and is not
  part of the self-pause decision.
- **No renewal retry after definitive loss.** That `(volume, epoch)` is skipped
  for renewal until the normal release path removes the hint or a new grant
  allocates a new epoch; a new epoch starts a fresh enforcement episode.
  Enforcement itself is still retried for a VM that remains unfenced (for
  example after a failed `write_unfenced` report delivery).
- **Expiry never transfers authority.** Renewal failure only pauses/stops this
  node's local writers; it never grants, steals, or transfers an epoch.
- **No auto-resume.** A VM paused or stopped by enforcement is not resumed when
  renewal later succeeds, and the durable per-VM fence makes that hold across a
  restart and across legacy reconcile passes. Recovery is an explicit operator
  `StartVm`/`RebootVm` (which clears the fence) or an E09 decision.

**Wiring and supervision.** `cmd/chv-agent` starts the worker from the same
place it constructs the shared `VolumeLeaseManager` (Core-managed and legacy
paths), passing the process `VmRuntime` as the pauser. All three startup paths
rebuild the attachment projection first and then reconstruct live-open
authority before the renewal worker is spawned, so a surviving VM's volume lease
is enforceable immediately after a restart. Core-managed and core-native call
the unfiltered `restore_open_authority()`; the legacy composition calls
`restore_open_authority_for()` with the VMs its runtime actually lists, leaving
a volume attached only to an absent VM to reconcile's create/open path so
`live_opens` is not double-counted. Core-native
(`start_core_native`) builds the manager after native-only activation and
starts the worker once with `AdapterLeasePauser` over the same
`CloudHypervisorAdapter` the Core runtime uses; the pauser treats anything
other than an observed `Running` VM — paused/stopped/created, or `NotFound` —
as `AlreadyNotRunning`. Each tick runs in a child task: a panic is logged and
the supervisor continues, and a tick that exceeds 5 s is aborted and retried on
the next cadence. Aborting a tick preserves its per-volume renewal state (see
above). The enforcement worker is owned by the renewer, so dropping or aborting
the renewal supervisor also aborts the worker and its in-flight jobs; a job
panic is logged without ending the worker, and its drop guard clears the
in-flight marker. Tests drive `VolumeLeaseRenewer::tick(now_unix_ms)` directly,
so no test sleeps; the supervisor and ladder tests use paused Tokio time.

Proved by:

| Test | Proves |
|---|---|
| `chv-agent-core::volume_lease_renewal::tests::successful_renewal_extends_expiry_and_persists` | renew at the cached epoch, refresh `expires_unix_ms`, persist to disk |
| `chv-agent-core::volume_lease_renewal::tests::transport_failure_keeps_retrying_without_pausing_before_the_ttl` | `UNAVAILABLE` is unknown; retries; no pause before `t_self_pause` |
| `chv-agent-core::volume_lease_renewal::tests::failure_past_the_ttl_pauses_attached_vm_once_logs_marker_and_keeps_the_lease` | `t_self_pause` pause once, `NFS_LEASE_SELF_PAUSED:` marker, hint retained |
| `chv-agent-core::volume_lease_renewal::tests::definitive_stale_pauses_immediately_and_stops_renewing_that_volume` | `NFS_LEASE_STALE` pauses immediately and is never retried |
| `chv-agent-core::volume_lease_renewal::tests::already_paused_vm_is_not_paused_twice_and_surfaces_no_error` | already paused → no-op, marker logged, no second pause |
| `chv-agent-core::volume_lease_renewal::tests::volume_without_an_attached_vm_pauses_nothing` | no attachment → no pause, lease kept |
| `chv-agent-core::volume_lease_renewal::tests::non_nfs_volumes_are_never_renewed` | non-`nfs` hints make zero CP calls |
| `chv-agent-core::volume_lease_renewal::tests::one_volumes_failure_does_not_stop_the_others` | a lost volume does not prevent the next volume renewing |
| `chv-agent-core::volume_lease_renewal::tests::renewal_releases_an_orphaned_pending_release_instead_of_renewing` | a hint with `live_opens == 0` and a pending release is released (not renewed), the hint is cleared and the witness released |
| `chv-agent-core::volume_lease_renewal::tests::adapter_pauser_pauses_a_running_vm_once` | the adapter-backed pauser pauses an observed `Running` VM exactly once |
| `chv-agent-core::volume_lease_renewal::tests::adapter_pauser_treats_paused_stopped_and_absent_vms_as_no_ops` | paused/stopped/absent VMs are `AlreadyPaused`/`AlreadyStopped` and never paused |
| `chv-agent-core::volume_lease_renewal::tests::adapter_pauser_stops_a_vm_for_lease_loss` | the hard-stop fallback stops the local VMM and treats an absent VM as already stopped |
| `chv-agent-core::volume_lease_renewal::tests::aborted_renewal_tick_keeps_the_first_failure_episode` | aborting a hung tick preserves `first_failure_unix_ms` instead of resetting the episode |
| `chv-agent-core::volume_lease_renewal::tests::in_flight_enforcement_is_not_clobbered_by_a_successful_renewal` | a success does not clear per-VM enforcement state under a running ladder; the deferred clear runs when the job finishes |
| `chv-agent-core::volume_lease_renewal::tests::a_successful_renewal_ends_the_episode_so_a_new_failure_pauses_again` | recovery ends the episode, so a later failure starts a new one and pauses again |
| `chv-agent-core::volume_lease_renewal::tests::renewal_result_is_discarded_when_the_epoch_changes_in_flight` | an epoch release + new grant during renewal discards the stale result instead of recording loss or pausing |
| `chv-agent-core::volume_lease_renewal::tests::unconfirmed_pause_falls_back_to_a_stop` | an unconfirmed pause triggers the hard-stop fallback and a confirmed stop fences the VM |
| `chv-agent-core::volume_lease_renewal::tests::unconfirmed_pause_and_stop_reports_write_unfenced_and_retries` | failed pause + failed stop reports `write_unfenced` and retries the ladder/report on the next tick |
| `chv-agent-core::volume_lease_renewal::tests::supervisor_pauses_once_at_the_threshold_across_an_aborted_tick` | with paused time, a hung tick does not postpone the `>= 30 s` pause; it happens once and is not repeated |
| `chv-agent-core::volume_lease_renewal::tests::aborting_the_supervisor_aborts_the_enforcement_worker_mid_job` | aborting the renewal supervisor stops the enforcement worker even while a hanging tick still holds the renewer, so the dropped job cannot later run its stop fallback |
| `chv-agent-core::volume_lease_client::tests::lease_rpc_timeout_returns_control_plane_unavailable_with_operation_and_volume` | a never-completing lease call times out as `ControlPlaneUnavailable` naming the operation and volume |
| `chv-agent-core::volume_lease_client::tests::timed_out_lease_rpc_releases_its_client_lock_and_is_retryable` | cancelling a timed-out lease call releases the client mutex for the next tick |
| `chv-agent-core::reconcile::tests::reconcile_reattach_skips_a_volume_with_a_live_open` | a second reconcile pass over a confirmed live open **and attachment** does not re-enter the grant or inflate `live_opens` |
| `chv-agent-core::reconcile::tests::reconcile_repairs_a_failed_attach_that_could_not_close` | an open whose attach failed and whose close failed is repaired through the cached handle: no second open and no second grant, then a steady-state skip |
| `chv-agent-core::reconcile::tests::reconcile_closes_a_stale_session_and_falls_through_to_a_full_open` | a cached session that answers `NOT_FOUND` is closed and released through the confirmed path, then the same pass opens and attaches afresh |
| `chv-agent-core::reconcile::tests::confirmed_detach_lets_the_next_pass_reattach` | a confirmed detach clears the attachment proof, so the next pass re-attaches on the still-live session |
| `chv-agent-core::reconcile::tests::lease_fenced_vm_is_neither_started_nor_recreated` | `paused`, `stopped`, and `unfenced` fences each block both the desired-Running start and the Failed-state re-create |
| `chv-agent-core::cache::tests::lease_fences_survive_a_cache_round_trip` | the per-VM fence map serializes and reloads with volume/epoch/action preserved |
| `chv-agent-core::agent_server::tests::successful_start_vm_clears_and_persists_the_lease_fence` | an explicit successful `StartVm` lifts the fence in memory and on disk |
| `chv-agent-core::agent_server::tests::failed_start_vm_keeps_the_lease_fence` | a failed explicit `StartVm` keeps the fence (memory and disk) |
| `chv-agent-core::agent_server::tests::delete_vm_removes_the_lease_fence` | `DeleteVm` removes the fence with the VM |
| `chv-agent-core::volume_lease_renewal::tests::confirmed_pause_records_and_persists_a_paused_fence` | a confirmed pause records a `paused` fence that survives a cache reload |
| `chv-agent-core::volume_lease_renewal::tests::confirmed_stop_after_unconfirmed_pause_records_a_stopped_fence` | a confirmed hard stop records a `stopped` fence that survives a cache reload |
| `chv-agent-core::volume_lease_renewal::tests::unconfirmed_pause_and_stop_records_an_unfenced_fence` | an unconfirmed pause+stop records an `unfenced` fence alongside the `write_unfenced` report |
| `chv-agent-core::volume_lease_renewal::tests::restored_hint_with_attachment_enforces_without_a_local_grant` | a restored hint plus a rebuilt attachment, with no `grant_live`, still runs pause → stop → `write_unfenced` |
| `chv-agent-core::volume_lease_renewal::tests::restore_open_authority_skips_foreign_or_unattached_hints` | startup restore only records local class-`nfs` hints that have attachments |

### Fail-closed `write_unfenced` report (E07.4, CP surface + agent invocation)

**Surface.** Additive only: `VolumeLeaseService` gains
`ReportVolumeLeaseViolation(ReportVolumeLeaseViolationRequest) returns
(ReportVolumeLeaseViolationResponse)`. The request carries the asserted node,
volume, committed epoch, `kind` (for example `write_unfenced`), and a reason;
the response is `recorded` (`true` on the durable closure, `false` on an
idempotent replay of the same violation). `VolumeLease` gains
`optional string violation_reason = 12`, so `GetVolumeLease` shows why a row is
closed. No existing message or field was renumbered. The comment block now
lists `ReportVolumeLeaseViolation` as the one non-granting agent RPC.

**Durable state.** Migration `0083_volume_lease_violation.sql` adds
`volume_lease.violation_reason TEXT` (no backfill). A `write_unfenced` report
reuses the existing `suspect` state instead of rebuilding the CHECK constraint:
`suspect` already means "authority is not trustworthy; refuse everything until
operator reconciliation". The store's `report_write_unfenced` runs one
`BEGIN IMMEDIATE` transaction and, only for the live row's owner at the reported
epoch, sets `state='suspect'` and
`violation_reason="<kind>: <reason>"`, keeping the owner, epoch, and
`expires_unix_ms` unchanged (a closure is not a renewal). A wrong node or epoch
is `NFS_LEASE_STALE`; no live row is `NFS_LEASE_FENCED`; another holder's row is
never mutated. Replaying the same violation returns `Ok(false)` and writes
nothing.

**Refusal matrix after a recorded report.** `acquire` (any node, including the
owner), `renew`, `release`, and the CP-internal `activate` all refuse
`NFS_LEASE_SUSPECT`; `get` returns `state=SUSPECT` plus the reason. Expiry does
not clear the row. A different volume still acquires normally. The resulting
`suspect` row (and a `fenced` row) can be cleared only through the admin-only,
evidence-recording `POST /admin/volumes/:id/lease/force-release` route: the
operator must present the inspected holder + epoch, re-type the holder (and,
for `suspect`, echo its durable `violation_reason`), and supply a non-empty
reason; the route records `operator-force-release: <admin>: <reason>` and an
audit row, and refuses a healthy `held`/handoff row
(`NFS_FORCE_RELEASE_REFUSED`). It is an operator attestation, not a proof the
old holder is dead, and there is no automatic or bulk reconciliation.

**Service and auth.** `server.rs` implements the RPC and calls
`enforce_peer_node_id` exactly like acquire/renew/release, so a peer certificate
cannot assert another node's id. An empty/whitespace `kind` is
`INVALID_ARGUMENT`. Store refusals map through the existing
`VolumeLeaseError → ControlPlaneServiceError` table. On a newly recorded
violation the service emits `tracing::error!` with the stable
`NFS_WRITE_UNFENCED` marker plus volume, node, epoch, kind, and reason; an
idempotent replay logs at `warn`. **Audit:** `VolumeLeaseServer` is constructed
with only the lease service — it has no `AuditLogRepository` — so there is no
ready tx-coupled audit-outbox helper on this path (the outbox/`record_grpc_audit`
path serves lifecycle and enrollment mutations, not this high-frequency
authority path). Wiring one in would be a new audit pipeline, so none was
invented. The durable evidence is the `volume_lease` row (state + reason) plus
the error log.

**Agent client surface (invoked by the enforcement ladder).** `VolumeLeaseAuthority` and
`ControlPlaneVolumeLease` gain `report_volume_lease_violation` (wrapped in the
4 s `LEASE_RPC_TIMEOUT` like every other lease call), and
`VolumeLeaseManager::report_write_unfenced(volume_id, epoch, reason)` sends
`kind = "write_unfenced"`. A delivery failure is logged at `warn` and returns
`false`; it never blocks the local pause/stop path. The enforcement worker
calls this method after an unconfirmed pause and stop, and an undelivered
report leaves the VM in the unfenced set for the next renewal tick to retry.
The renewal refcounts and release accounting are unchanged: the enforcement
path never releases authority.

Proved by:

| Test | Proves |
|---|---|
| `chv-controlplane-store::volume_lease::tests::write_unfenced_report_closes_the_volume_and_refuses_every_transition` | owner report → `suspect` + reason; replay `false`; wrong node/epoch `Stale`; absent row `Fenced`; acquire/renew/release refuse `Suspect`; another volume still acquires |
| `chv-controlplane-store::volume_lease::tests::migration_0083_applies_to_a_database_at_0082_and_reporting_works_after_it` | 0083 adds `violation_reason` to an 0082 database; acquire/report/get work after the upgrade |
| `chv-controlplane-service::volume_lease::tests::write_unfenced_report_closes_the_volume_and_get_surfaces_the_reason` | service records, replay is idempotent, `Get` exposes state + reason, a new grant is refused `NFS_LEASE_SUSPECT` |
| `chv-controlplane-service::volume_lease::tests::write_unfenced_report_rejects_an_empty_kind` | empty kind is `INVALID_ARGUMENT` and does not close the volume |
| `chv-controlplane-service::volume_lease::tests::write_unfenced_report_rejects_over_long_kind_and_reason_without_writing` | `kind` > 64 bytes or `reason` > 512 bytes is `INVALID_ARGUMENT` naming field/limit; nothing is written |
| `chv-controlplane-service::volume_lease::tests::write_unfenced_report_binds_the_asserted_node_to_the_peer_identity` | a mismatched mTLS peer is `PERMISSION_DENIED` before the store; the matching peer records |
| `chv-agent-core::volume_lease_client::tests::report_violation_rpc_is_bounded_and_names_the_volume_and_operation` | the report call is bounded by `LEASE_RPC_TIMEOUT` and elapse is `ControlPlaneUnavailable` naming the operation/volume |
| `chv-agent-core::volume_lease_client::tests::report_write_unfenced_sends_the_kind_and_swallows_a_delivery_failure` | sends `write_unfenced` with this node's id/epoch; a failed delivery returns `false` without panicking |

### Not yet implemented (must not be claimed)

- **Release on confirmed VM stop**: `stop_vm` stops the VMM but intentionally
  does not close stord sessions, so the volume stays `held` on the stopping
  node and a later start on another node is refused `NFS_LEASE_HELD` until an
  explicit detach/delete releases it. The renewal worker keeps extending the
  live open, so the lease will **not** expire while the stop-release slice is
  missing; waiting for expiry is not a cross-node restart path. This is
  deferred deliberately: the source must keep write authority until the E09
  cutover confirms that both the VMM and the stord session are closed;
  releasing on the stop request alone would drop authority while a stopped VM
  can still be resumed locally. Operator consequence: cross-node restart of a
  *stopped* (not deleted) VM requires an explicit detach (or delete), not a
  wait for lease expiry.
- **Standby create under a `handoff_prepared` ticket**: stord now implements a
  non-writable standby open (`OpenVolumeRequest.standby`) that verifies a live
  source witness names the same export without minting `E+1` or rewriting the
  record. The E09/agent slice still owns presenting the destination
  `handoff_prepared` ticket and the source-stop + CP `activate` cutover.
- **Activation RPC**: intentionally none. `VolumeLeaseRepository::activate` is
  CP-internal; the E09 orchestrator must verify the source stopped before
  calling it. Adding an agent-facing activation RPC would be a split-brain
  regression, not a feature.
- **Attach/detach lease gating**: attach now opens through the same resource
  seam as create (CP grant before the stord open), so a conflicting writer is
  refused before the volume is opened; detach removes the device, detaches the
  session, closes it, and releases. The multi-host attach race is covered by
  the lease suites, not a real-export lane. Destroy gating and the
  `expected_generation` precondition (contract §4 rule 10) **are** implemented
  end-to-end: the BFF requires a caller-supplied generation and compares it to
  the current `volume_desired_state.desired_generation` in the tombstone
  transaction (typed 409 `NFS_DESTROY_GENERATION_MISMATCH`), journals it on the
  operation (migration `0084_operations_expected_generation.sql`), dispatch
  refuses a `DeleteVolume` operation with no stored `expected_generation`, and
  the agent requires equality with the generation it last observed for the
  volume (fail closed when unobserved). A pre-upgrade volume with no agent
  observation is backfilled by dispatch over the side-effect-free
  `ObserveVolumeGeneration` RPC before the destroy; the BFF accept-time
  comparison remains the authoritative guard. The agent's final destroy gate
  confirms the CP release, no remaining local live open, and no cached hint.
  Destroy gating is unit/integration-tested only; no multi-host lab run was
  made.
- **E08 locator/copy/commit**: the E07 `export_ref` registry/resolver is
  implemented, but it proves canonical `(server, export_path)` identity linkage
  only, not dataset/fsid lineage. The E08 `storage_pool_ref` /
  `nfs:<export_id>/<relative>` locator and copy/commit flow remain
  unimplemented; E08 must reuse this registry/resolver model, not add a second
  locator.
- **Operator reconciliation is admin-only and evidence-recording**: the
  `suspect`/`fenced` force-release route exists (holder + epoch precondition,
  a second confirmation re-typing the holder and, for `suspect`, echoing its
  `violation_reason`, non-empty reason, audit row); it deliberately cannot
  clear a healthy `held` row, there is no bulk or automatic reconciliation,
  and it is an attestation rather than a proof of holder death.
- **CP restart / HA reconciliation** of in-flight handoffs.
- **Core-native hint visibility**: core-native persists lease hints only in
  `<cache_path>.lease-hints.json`, never in `cache.json` (the native-only
  activation fence forbids a live NodeCache there). Tooling that reads only
  `cache.json` will not see core-native lease hints. Unifying the two
  projections would require a store change, not a second writer to the fenced
  file.
- **Metrics/audit**: `stord_release_volume_lease_total` counts releases, but
  there is no lease-specific metric increment for the CP decisions; the
  witness decision is logged (`info`) with `volume_id`, `holder`, `epoch`.

## Refusal matrix (epic §8)

| Code | Condition | Status in this slice |
|---|---|---|
| `NFS_EXPORT_UNMOUNTED` | path is not a mountpoint, the export is gone, or a linked node reports a different canonical export identity | implemented: probe status, placement gate, stord open/destroy fence, linked resolver wrong-export refusal |
| `NFS_FACTS_STALE` | no report, older than the inventory bound, future-skewed, or class unadvertised | implemented at create/delete/VM dispatch and linked resolver |
| `NFS_EXPORT_UNKNOWN` | linked `export_ref` is not registered | implemented: registry resolver fails closed (400 at BFF/lifecycle) |
| `NFS_EXPORT_DISABLED` | linked placement resolves a disabled export | implemented: placement-only refusal (400); cleanup (detach/delete) still resolves existing linkage |
| `NFS_EXPORT_IDENTITY_MISMATCH` | `mount_source`/`fsid` differs, or a linked `export_ref` has an ambiguous canonical `(server, export_path)` identity | implemented as a typed reason at the stord export fence (`BackendUnavailable`), as `Conflict` when the witness record's `export_fsid` differs from the locator, and as linked-surface 409 when the registry canonical identity is ambiguous |
| `NFS_PATH_MISMATCH` (migration wire alias `MIGRATION_DEST_PATH_MISMATCH`) | legacy/unlinked or migration preflight local path differs; the linked E07 resolver ignores the registry's informational `mount_path` | implemented at legacy/migration path preflight; not required for E07 linked resolution |
| `NFS_LEASE_HELD` | another node holds a live lease | implemented: CP grant/epoch authority, witness held record, agent acquire-before-open (no stord open on refusal) |
| `NFS_LEASE_STALE` | recorded epoch behind the CP grant | implemented: CP renew/release epoch check (and CP-internal activation checks its ticket epoch); stord witness refuses equal-epoch/different-holder, replay-of-released-epoch, and release epoch mismatches; agent logs and keeps the hint |
| `NFS_WRONG_IMAGE_TYPE` | qcow2 requested for `migratable=true` | implemented at create and open seam (`InvalidArgument`) |
| `NFS_READ_ONLY_UNSUPPORTED` | a `read_only` disk requests class `nfs` | implemented at CP dispatch (before facts) and at the agent before lease acquisition (`InvalidArgument`, no retry) |
| `NFS_BUFFERED_IO_NOT_MIGRATABLE` (wire `MIGRATION_DISK_BUFFERED_IO`) | migratable disk not opened with `direct=true` | implemented (#869 W2): the applied spec is inspected; an absent/malformed fragment is refused `MIGRATION_DISK_SPEC_UNRESOLVED` rather than admitted |
| `NFS_LEASE_FENCED` | caller presents a stale epoch | implemented: CP refusal of a fenced claim, stord refuses a witness epoch higher than the grant and an `nfs` open with no grant, agent fail-closed acquire |
| `NFS_CAPACITY_EXHAUSTED` | fresh free space below request, `ENOSPC` at create/open, or a copy-time `ENOSPC`/`EDQUOT` on an `nfs`-class volume (restore is the reachable copy path until the #968 source fence is lifted for snapshot/clone, E11) | implemented in CP create dispatch, stord create/open, and the stord copy path (`ResourceExhausted`) |
| `NFS_UID_MISMATCH` | probe file ownership differs from the cluster identity | implemented (#869 W2): every fresh eligible node's probe `uid`/`gid` must match on the same canonical export identity; divergence is `AccessDenied` (403 at the BFF) and the row stays eligible |
| `NFS_LEASE_SUSPECT` | `write_unfenced` report or suspect row; all transitions refused | implemented: CP `report_write_unfenced` closes the row as `suspect` with durable `violation_reason`; acquire/renew/release/activate refuse until admin force-release |
| `NFS_LEASE_UNFENCED` | conceptual/legacy label for holder unable to pause or stop after renewal failure; **not emitted as a wire code** | represented by the implemented agent pause -> stop -> `write_unfenced` report (including active-grant TTL expiry and restored-hint paths), CP closing the volume as `suspect`, and subsequent `NFS_LEASE_SUSPECT` refusals; agent client keeps a defensive/legacy classification only. Unit/integration only; no real-VMM lane |
| `NFS_FORCE_RELEASE_CONFIRMATION_REQUIRED` / `NFS_FORCE_RELEASE_HOLDER_CONFIRMATION_REQUIRED` / `NFS_FORCE_RELEASE_VIOLATION_CONFIRMATION_REQUIRED` | admin force-release `confirm`, holder re-type, or `suspect` violation-reason echo missing/wrong | implemented: admin route refuses 400 before mutation |
| `NFS_FORCE_RELEASE_REFUSED` | admin force-release targets a healthy `held`/handoff row | implemented: admin route/store refuse 409; only `suspect`/`fenced` rows may be cleared |

## Commands and results

```bash
cargo fmt --all
cargo test -p chv-controlplane-service nfs
cargo test -p chv-controlplane-store nfs
cargo test -p chv-controlplane-store volume_lease
cargo test -p chv-controlplane-service volume_lease
cargo build -p control-plane-node-api
cargo build -p chv-stord-api
cargo test -p chv-stord-backends
cargo test -p chv-stord-core
cargo test -p chv-agent-core nfs
cargo test -p chv-agent-core volume_lease
cargo test -p chv-agent-core volume_lease_renewal
cargo test -p chv-agent-core
cargo test -p chv-agent
cargo test -p cellhv-nodecache-migration
cargo clippy -p chv-agent-core -p chv-agent --all-targets -- -D warnings
cargo check --workspace --all-targets
./scripts/check-no-println.sh
cargo test -p chv-stord-core --test smoke
cargo clippy -p chv-controlplane-service -p chv-stord-backends \
  -p chv-controlplane-store --all-targets -- -D warnings
cargo clippy -p chv-stord-core -p chv-stord-backends -p chv-stord-api \
  --all-targets -- -D warnings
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
| `chv-stord-backends` | 126 passed, 0 failed, 3 ignored (unit); `lvm_real` 11 ignored (root-gated) |
| `chv-agent-core nfs` | 68 passed, 0 failed (the root-gated real-NFS probe stays ignored) |
| `chv-agent-core volume_lease` | 55 passed, 0 failed (29 client + 25 renewal/self-pause + 1 cache round-trip) |
| `chv-agent-core volume_lease_renewal` | 25 passed, 0 failed |
| `chv-agent-core` (full) | 528 passed, 0 failed, 1 skipped (527 lib + 1 integration; the skipped test is the root-gated real-NFS probe) |
| `chv-agent` | 28 passed, 0 failed (27 lib + 1 integration) |
| `cellhv-nodecache-migration` | 15 passed, 0 failed (accepts and ignores both `volume_leases` and `lease_fenced_vms`) |
| clippy (`chv-agent-core` + `chv-agent`, all targets, `-D warnings`) | clean |
| `cargo check --workspace --all-targets` | clean |
| `check-no-println.sh` | passed |
| `cargo build -p chv-stord-api` | clean (proto regenerated additively) |
| `chv-stord-core` | 129 lib + 43 integration passed, 0 failed (includes the 30 witness/handler tests) |
| `chv-stord-core --test smoke` | 15 passed, 0 failed |
| clippy (control-plane/stord crates, all targets, `-D warnings`) | clean |
| `check-docs-links.py` | OK |

### Deep-review fix wave (2026-12-10)

Re-run after the lease-lifecycle fixes (hint persistence refusal, per-volume
open serialization/concurrent-open refusal, and the one shared create unwind
plus the reconcile re-attach confirmed-close gate):

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo nextest run -p chv-agent-core --no-fail-fast` | 482 passed, 0 failed, 1 skipped |
| `cargo nextest run -p chv-agent -p chv-controlplane-service -p chv-controlplane-store -p chv-stord-core -p chv-stord-backends --no-fail-fast` | 1312 passed, 0 failed, 20 skipped |
| `cargo nextest run -p chv-agent-runtime-ch --no-fail-fast` | 180 passed, 0 failed |
| `cargo clippy -p chv-agent-core -p chv-agent-runtime-ch -p chv-agent -p chv-controlplane-service --all-targets -- -D warnings` | clean |
| `cargo check --workspace --all-targets` | clean |
| `cargo test -p chv-agent-core -p chv-agent-runtime-ch -p chv-agent --doc` | 0 doctests (clean) |
| `./scripts/check-no-println.sh` | passed |
| `python3 -B scripts/check-docs-links.py` | OK |

No multi-host NFS lane was run in this wave; the “Not run” table above still
applies unchanged. The counts in this table are historical for that wave; the
current observed `chv-agent-core` count is 528 passed + 1 ignored (see the
“Commands and results” table above), which includes the round-1/round-2 tests.

## Round-1 review fixes (2026-12-11)

Unit/integration fixes for the round-1 review; no multi-host lane was run for
them.

- **B1 — restored-hint enforcement.** Core-managed and Core-native startup now
  call `VolumeLeaseManager::restore_open_authority()` after rebuilding the
  attachment projection and before spawning renewal. A local class-`nfs` hint
  with attachments gets `live_opens = attached count`, so the pause → stop →
  `write_unfenced` ladder runs for a VM that survived a restart without a
  local `grant_for_open`. The legacy mode keeps relying on its reconcile
  re-attach (restoring authority there would suppress the required stord
  re-open).
- **B2 — tombstone is authoritative to acquisition.** `VolumeLeaseRepository::
  acquire` refuses `volume_desired_state.desired_status = 'Deleting'` inside
  the same `BEGIN IMMEDIATE` transaction as the grant, returning
  `NFS_VOLUME_DELETING` (service `LeaseRefused`/`Conflict`). The agent's “no
  local claim” release no-op is safe only because a volume tombstoned for
  deletion can no longer be acquired by another node. Round 1 did **not** fence
  `renew`; that residual window is fixed under R2-1 below.
- **B3 — `expected_generation` end-to-end.** The BFF requires it, compares it
  to the pre-tombstone generation in the tombstone transaction (typed 409
  `NFS_DESTROY_GENERATION_MISMATCH`), and journals it (`0084`); dispatch
  refuses a `DeleteVolume` without it and passes it to the agent, which
  requires equality with its last observed volume generation and fails closed
  when unobserved.
- **B4 — create does not keep the lease.** A successful standalone create
  closes its provisioning session and releases the lease before returning; it
  never caches the closed handle. Attach re-acquires and detach releases, so an
  unattached volume is available to another node.

| Test | Proves |
|---|---|
| `chv-agent-core::volume_lease_renewal::tests::restored_hint_with_attachment_enforces_without_a_local_grant` | restored hint + attachment enforces without `grant_live` |
| `chv-agent-core::volume_lease_renewal::tests::restore_open_authority_skips_foreign_or_unattached_hints` | restore is local/class-`nfs`/attached only |
| `chv-controlplane-store::volume_lease::tests::acquire_refuses_a_volume_tombstoned_for_deletion` | acquire refuses `Deleting` in the grant transaction |
| `chv-controlplane-store::volume_lease::tests::deletion_tombstone_also_refuses_the_current_holders_next_acquire` | a lapsed holder cannot re-acquire past the tombstone |
| `chv-webui-bff::volume_delete_route::tests::delete_requires_the_observed_generation_and_refuses_a_stale_one` | missing generation is 400; stale is typed 409 and journals nothing |
| `chv-agent-core::agent_server::tests::delete_volume_requires_the_expected_generation_to_match` | agent requires equality and fails closed when unobserved |
| `chv-agent-core::agent_server::tests::standalone_nfs_create_attach_detach_returns_authority_to_the_cluster` | create and detach both release; attach re-acquires; no hint/handle survives |

### Verification for this wave

| Command | Result |
|---|---|
| `cargo test -p chv-agent-core create_volume` | 11 passed |
| `cargo test -p chv-agent-core delete_volume` | 11 passed |
| `cargo test -p chv-agent-core volume_lease` | 52 passed |
| `cargo test -p chv-controlplane-store volume_lease` | 15 passed |
| `cargo test -p chv-controlplane-service` | 740 passed, 6 ignored |
| `cargo test -p chv-webui-bff` | 526 passed across all targets |
| `cargo test -p chv-agent` | 28 passed |
| `cargo test -p chvctl volume_delete_row` | 1 passed |
| UI `npm run build` and `vitest run src/lib/webui/volume-delete.test.ts` | build clean; 7 passed |

## Round-2 review fixes (2026-12-11)

Unit/integration fixes for the round-2 review; no multi-host lane was run for
them.

- **R2-1 — `renew` honors the deletion tombstone.** `VolumeLeaseRepository::
  renew` now re-checks `volume_desired_state.desired_status = 'Deleting'`
  inside its own `BEGIN IMMEDIATE` transaction, before extending the TTL, and
  returns the same `NFS_VOLUME_DELETING` (`LeaseRefused`/`Conflict`) as
  `acquire`. The destroy gate deliberately treats an expired `held` row as
  clear, so before this fix a holder with a live open could renew after the
  dispatch read, un-expire the row, and keep writing while the destroying node
  unlinked the backing file. The round-1 test that called `acquire` is renamed
  so it cannot be read as covering renew; direct-renew and
  dispatch-then-renew interleaving tests are added.
- **R2-2 — pre-upgrade volumes can still be destroyed.** A volume created or
  attached before the agent recorded `volume_generations` has no local
  observation, so the destroy equality check deterministically refused it
  after the BFF had already committed the tombstone. Delete dispatch now
  backfills the journaled caller `expected_generation` over the new
  `ObserveVolumeGeneration` RPC before the `DeleteVolume` carrier. The RPC is
  authenticated by the agent's existing interceptor, side-effect-free (it
  records a generation; it never opens, mounts, attaches, or destroys),
  idempotent, and monotonic (an older value never replaces a newer
  observation). The BFF's accept-time comparison against
  `volume_desired_state.desired_generation` remains the authoritative guard;
  the agent equality check stays defense in depth. No migration was needed;
  `0084_operations_expected_generation.sql` remains the only new E07
  migration.

| Test | Proves |
|---|---|
| `chv-controlplane-store::volume_lease::tests::renew_refuses_a_volume_tombstoned_for_deletion` | a direct renew on a tombstoned volume is refused and does not extend the TTL |
| `chv-controlplane-store::volume_lease::tests::late_renew_cannot_undo_a_destroy_dispatch_that_cleared_an_expired_lease` | after dispatch clears an expired row and the tombstone commits, the late renew is refused and the row stays expired |
| `chv-agent-core::agent_server::tests::pre_upgrade_volume_is_backfilled_before_delete` | a volume with no observation fails closed before backfill, then deletes after a monotonic, idempotent seed |
| `chv-controlplane-service::orchestrator::tests::delete_volume_dispatch_backfills_the_agent_generation_before_destroy` | dispatch seeds the agent with the caller's pre-bump generation before the destroy, and the delete carries the same value |

| Command | Result |
|---|---|
| `cargo fmt --all --check` | clean |
| `cargo clippy -p chv-agent-core -p chv-controlplane-store -p chv-controlplane-service -p chv-webui-bff -p chv-agent --all-targets -- -D warnings` | clean |
| `cargo test -p chv-agent-core volume_lease` | 55 passed |
| `cargo test -p chv-controlplane-store volume_lease` | 17 passed |
| `cargo test -p chv-controlplane-service` | 742 passed, 6 ignored |
| `cargo test -p chv-webui-bff` | 527 passed |
| `cargo test -p chv-agent` | 28 passed |
| `cd ui && npm run build` | clean |
| `cd ui && npx vitest run` | 453 passed |

These were run on the final branch state, which also contains the concurrent
lease-fence and UI commits pushed alongside this wave; R2-1/R2-2 did not touch
the UI themselves.

## Round-2 agent fixes: durable fence and attachment repair (2026-12-11)

These two fixes are unit/integration-tested only; **no multi-host lab run was
made for them**, and no KVM/NFS lane was run.

- **Durable per-VM lease fence.** A confirmed pause/stop used to exist only in
  the in-process enforcement book, so legacy reconcile could start or re-create
  the VM on its next `TenantReady` pass (or after an agent restart). Enforcement
  now writes `NodeCache.lease_fenced_vms` for every VM in the batch —
  `{ volume_id, epoch, action }` with action `paused`, `stopped`, or `unfenced`
  — and persists the cache once per batch. Both legacy reconcile start paths
  (desired-Running start and Failed-state re-create) skip a fenced VM with the
  stable `NFS_LEASE_FENCED_VM:` marker. Only a successful explicit
  `StartVm`/`RebootVm` clears and persists the clear; a delete removes it; a
  failed explicit start keeps it; reconcile, renewal, recovery, and attach never
  clear it. `LeasePauseOutcome::AlreadyNotRunning` was split into
  `AlreadyPaused`/`AlreadyStopped` so the recorded action is accurate.

- **Attachment repair instead of permanent suppression.** Reconcile's duplicate
  guard used `has_live_open(volume)` alone. An open that succeeded followed by
  an attach failure and a failed close left a live open with no attachment, so
  every later pass skipped the disk forever. The guard is now
  `has_live_open(volume) && is_attached(volume, vm)`, with the attachment proof
  cleared on every confirmed detach/close. When live but unattached, reconcile
  repairs the attachment through the cached handle (no second open, no second
  grant). A `NOT_FOUND` stale session is closed and released through the normal
  confirmed-close path, then the same pass falls through to a full open and
  attach. Other repair failures log at `warn` and retry on the next pass. The
  per-process attachment proof is deliberately **not** rebuilt by startup's
  `restore_open_authority`; the first post-restart pass re-attaches once.
- **Changed expectation.** The pause-outcome enum split changed one existing
  adapter test's expected variant (now `AlreadyPaused`/`AlreadyStopped`); the
  test still asserts that no pause is issued. No TTL, renewal cadence, ladder
  timeout, worker-supervision, or epoch-discard semantics changed.

## Round-3 review fixes (2026-12-11)

Unit/integration fix for the round-3 authority review; no multi-host lane was
run for it.

- **R3-1 — an idempotency replay is scoped to the same payload.** The
  `delete-volume-{id}` replay returned the recorded outcome before the
  generation guard, and the recorded-operation lookup selected only
  `operation_id`/`status`. A retry that presented a *different*
  `expected_generation` therefore received an unqualified 200 for the original
  request, which contract §6.1 (changed payload under one idempotency key is
  `CONFLICT`) forbids. `find_recorded_operation` now also reads the journaled
  `operations.expected_generation` (migration `0084`), and a delete retry
  compares it with the request inside the same `BEGIN IMMEDIATE` transaction:
  an identical payload replays the recorded task, a different one is a typed
  409 `CONFLICT` with no second tombstone, operation, or generation bump. A
  `NULL` journal value (a row written before `0084`, when the delete request
  had no generation) still replays and logs the unverifiable precondition. The
  other replay call sites (delete/resize VM) have no precondition in their
  payload and are unchanged.
- **R3-2 — migration comment corrected.** `0082_volume_lease.sql` claimed no
  transition API can produce `fenced` or `suspect`; `suspect` is produced by
  the violation-report path (`0083`, `ReportVolumeLeaseViolation`). `fenced`
  still has no producer.

The retry test now pins the generation explicitly instead of re-reading it
between calls, so it exercises the same-payload replay; a second test covers
the changed-payload conflict.

| Test | Proves |
|---|---|
| `chv-webui-bff::volume_delete_route::idempotent_retry_replays_the_recorded_outcome` | an identical generation replays the recorded task with no second operation or bump |
| `chv-webui-bff::volume_delete_route::idempotent_retry_with_a_changed_generation_conflicts` | a changed generation is 409 `CONFLICT`, journaling nothing and keeping the original precondition |

| Command | Result |
|---|---|
| `cargo nextest run -p chv-webui-bff --test volume_delete_route` | 24 passed |
| `cargo clippy -p chv-webui-bff --all-targets -- -D warnings` | clean |

## Round-4 agent review fixes (2026-12-11)

Unit/integration fix for the final agent-runtime acceptance review; no
multi-host, KVM, real-NFS, or 3/5-node lane ran for it.

- **F1 — an explicit start/reboot proves the current epoch.**
  `VolumeLeaseManager::verify_start_authority` reads the live CP
  `volume_lease` row for every attached `nfs` volume (class from the cached
  hint, or the VM's disk spec when the hint is absent) and requires this node
  as owner, the exact cached epoch, state `held`, and an unexpired row. A
  missing hint, a foreign owner, a moved epoch, `handoff_prepared`, expiry, or
  a missing row refuses with `NFS_LEASE_FENCED`; a CP error propagates (fail
  closed). It never acquires, renews, or releases. `agent_server::{start_vm,
  reboot_vm}` run it before any runtime/Core work in both authority modes.
- **F2 — the Core executor consults the fence.**
  `chv-agent-runtime-ch::core_runtime::LeaseFenceOracle` is implemented by
  `chv-agent-core::CacheLeaseFenceOracle` and wired into the core-managed and
  core-native compositions. The verified handler persists its operation id on
  the existing durable fence before submitting, the executor admits only that
  id, and a successful adapter start clears and persists the fence. An
  enforcement rewrite (which always writes no authorization) invalidates a
  stale authorization, and a failed submission withdraws it while keeping the
  fence. Legacy `agent_server` clears the fence only after its runtime start
  succeeds.
- **F3 — every restart path reconstructs live-open authority.**
  `restore_open_authority` now delegates to `restore_open_authority_for` with
  all projected VMs; the legacy composition passes the VMs its runtime lists.
  A volume attached only to an absent VM is left to reconcile's create/open
  path so `live_opens` is not double-counted, and an existing `OpenGrant` is
  never replaced.
- **F4 — the automatic CREATE pass honours the fence.**
  `reconcile::create_one_vm` checks the durable fence before any stord/nwd
  contact, so a desired VM absent from the runtime is neither provisioned nor
  booted while fenced.
- **F5 — a retried create repairs a leftover provisioning session.**
  After a failed provisioning close the handle and lease are kept
  (`live_opens == 1`, no attachment). An identical retry closes the cached
  handle once, releases the lease, evicts the handle, and reports success
  without a second `open_volume`; an in-band `NOT_FOUND` close counts as
  already gone. Any other close error keeps the handle and lease and fails as
  before.
- **F6 — every delete path clears the fence.** `NodeCache::remove_vm_state`
  now removes the lease fence, so the explicit `DeleteVm` handler, legacy
  reconcile's delete pass, and the Core projection all clear it. No automatic
  start/recovery path calls it.
- **F7 — legacy `ResumeVm` is epoch-gated.** A confirmed enforcement pause
  leaves a `paused` fence and the ladder does not advance to a stop, so a
  legacy resume was the remaining path back to a stale writer. `resume_vm`
  now applies the same current-epoch verification as `StartVm`/`RebootVm`
  before `vm_runtime.resume_vm`; a refusal is `FAILED_PRECONDITION` with
  `NFS_LEASE_FENCED` and never reaches the runtime. The fence is **not**
  cleared by a successful resume (contract §4 rule 8 names only
  start/reboot/delete), and the admitted decision is logged with the stable
  marker. The Core branch stays `unimplemented` because Core M1 does not model
  resume.

| Test | Proves |
|---|---|
| `chv-agent-core::volume_lease_client::tests::verify_start_authority_accepts_the_current_held_epoch` | the current epoch held by this node is accepted |
| `chv-agent-core::volume_lease_client::tests::verify_start_authority_refuses_*`, `verify_start_authority_checks_the_fenced_volume_without_attachment_state` | foreign owner, newer epoch, `handoff_prepared`, expiry, missing row, and missing hint refuse; a lost attachment projection still checks the fenced volume; a CP error fails closed; non-`nfs` volumes are untouched |
| `chv-agent-core::agent_server::tests::fenced_start_refuses_*`, `fenced_reboot_refuses_without_current_authority` | `StartVm`/`RebootVm` refuse before the runtime and keep the fence in memory and on disk |
| `chv-agent-core::agent_server::tests::successful_start_vm_clears_and_persists_the_lease_fence`, `failed_start_vm_keeps_the_lease_fence` | only a successful explicit start lifts the fence |
| `chv-agent-core::agent_server::tests::fenced_resume_refuses_*`, `fenced_resume_fails_closed_when_the_cp_is_unavailable` | a fenced paused VM's resume refuses before the runtime (foreign owner, moved epoch, expiry, missing hint, CP unavailable) and keeps the fence |
| `chv-agent-core::agent_server::tests::fenced_resume_admits_the_current_held_epoch_and_keeps_the_fence`, `unfenced_resume_skips_the_volume_lease_authority` | a current-epoch resume reaches the runtime but retains the fence; an unfenced resume makes no CP call |
| `chv-agent-core::agent_server::tests::retried_create_repairs_the_leftover_provisioning_session_without_a_second_open`, `..._treats_a_not_found_close_as_already_gone` | F5 repair with exactly one open and one release |
| `chv-agent-core::cache::tests::lease_fence_authorization_is_operation_scoped_and_round_trips`, `cache_tracks_and_removes_vm_attachment_state` | operation-scoped authorization, enforcement rewrite invalidation, legacy deserialization, and delete clearing |
| `chv-agent-core::lease_fence_oracle::tests::*` | the NodeCache oracle admits only the authorized operation and persists the clear once |
| `chv-agent-runtime-ch::core_runtime_test::{lease_fenced_start_and_reboot_are_refused_before_the_adapter, authorized_start_is_admitted_and_clears_the_fence, enforcement_rewrite_invalidates_a_prior_start_authorization}` | the Core executor refuses before the adapter, admits the authorized id, and never clears on a stale rewrite |
| `chv-agent-core::reconcile::tests::lease_fenced_vm_is_neither_started_nor_recreated` | the desired-Running, Failed-recreate, and pure CREATE branches all honour the fence |
| `chv-agent-core::volume_lease_renewal::tests::restore_open_authority_for_restores_live_vms_and_leaves_absent_ones`, `restore_open_authority_for_never_replaces_an_existing_grant` | the legacy filter restores enforceable live VMs only and never replaces an open grant |

| Command | Result |
|---|---|
| `cargo nextest run -p chv-agent-core -p chv-agent-runtime-ch --no-fail-fast` | 744 passed, 1 skipped |
| `cargo clippy -p chv-agent-core -p chv-agent-runtime-ch --all-targets -- -D warnings` | clean |
| `cargo check --workspace --all-targets` | clean |
| `./scripts/check-no-println.sh` | passed |
| `python3 -B scripts/check-docs-links.py` | OK (16 files) |

## Real-export lab lane (2026-12-11)

First end-to-end run of the `nfs` class against a **real** NFS export on
**two nested-KVM hypervisor VMs**, driven by a dedicated 2-node control plane
(`feat/e07-nfs` at `6ed3d00c`). This is a lab lane, not multi-host
qualification: it proves the create→lease→witness→visibility→destroy wiring
against a real server, and it is where D1 was found.

Topology: CP on the lab host (`192.168.122.1:8445` gRPC, `127.0.0.1:8099` BFF,
SQLite file DB), nodes `chv-a` (`192.168.122.11`) and `chv-b`
(`192.168.122.12`) enrolled over TCP mTLS generation 1 with one-time bootstrap
tokens, and the host's `/srv/chv-shared` exported to both as NFSv4.2 at the
identical mount path `/mnt/chv-shared`. Both agents ran the legacy-stord
composition (the BFF refuses volume create/delete on core-managed nodes), with
the opt-in warning `authority_mode=legacy` logged.

| Step | Result |
|---|---|
| Dedicated CP up, 84 migrations, `/health` 200 | PASS |
| Two distinct one-time tokens, node-local plaintext, both consumed | PASS |
| TCP/mTLS enrollment, generation 1, managed client+server identities | PASS |
| Both nodes advertise `nfs` (`node_nfs_mounts` `status=ok`, writable, sparse) | PASS |
| Create 1 GiB `nfs`/`raw`/`migratable` volume on `chv-a` | PASS |
| Lease acquired epoch 1 (`purpose=write`, owner `chv-a`), witness written, agent hint observed, then released on create close | PASS |
| Marker at offset 4096 on `chv-a` read back on `chv-b`; both report `size=1073741824 blocks=8` (sparse preserved) | PASS |
| Wrong `expected_generation` delete → 409 `NFS_DESTROY_GENERATION_MISMATCH` | PASS |
| Live-lease delete → 409 `NFS_LEASE_HELD`; no tombstone journalled; delete accepted after release | PASS |
| Correct-generation delete → file gone on host and both mounts, `sessions=0`, agent hints empty | PASS |
| Same-key delete replay returns the recorded outcome | PASS |
| Export witness released as part of the lane | **FAIL — D1** (fixed in this wave) |
| Tombstoned volume still listed/get-able as `Deleting` | **FAIL — D3** (separate issue) |

Findings that came out of this lane and their disposition:

- **D1 (fixed here).** The agent's witness release sent
  `BackendLocator.options = {}`, so stord refused every class-`nfs` release with
  `invalid argument: nfs_mount_path` and the `.chv/leases/<id>.lease` file
  stayed `held` for every create close (reproduced on the second volume too).
  The CP lease is still the sole arbiter and a later epoch overwrites the stale
  witness, so this was a forensic/observation defect, not an authority defect —
  but a destroyed volume is never re-acquired, so its witness stayed `held`
  forever. Fixed by persisting the locator options on the lease hint and
  presenting them on release (see “Final review wave” below); the lab witness
  was repaired with an out-of-tree `ReleaseVolumeLease` call to confirm stord's
  side of the contract before the fix.
- **D2 (documented).** Neither packaged unit granted the export path in
  `ReadWritePaths`, so under `ProtectSystem=strict` the probe got `EROFS`
  (`Read-only file system (os error 30)`), the `nfs` class was never
  advertised, and stord could not create files. The lane used operator drop-ins
  for both units; the packaged units are unchanged and the requirement is now
  documented in [spec §5.4.1](../../specs/cluster/nfs-shared-storage-spec.md)
  and as a commented example in both units.
- **D3 (deferred, [#887](https://github.com/o3kio/chv/issues/887)).** A
  succeeded delete leaves the `volumes` row
  (by design) but `/v1/volumes` and `/v1/volumes/get` still return it as
  `Deleting`, contradicting [chvctl spec](../../specs/ops/chvctl-cli-spec.md).
  A projection/contract decision, not a lease defect; out of E07's scope.
- **D4 (fixed here).** The create-completion release was recorded with
  `release_reason=volume_delete`, so the CP audit trail claimed a destroy for a
  create. Now `create_provisioning_complete` (and
  `create_provisioning_failed` for the two create-unwind paths).
- **D5 (expected).** A transient `derived_health=suspect` at
  `inventory_age_seconds=46` against the 45 s freshness bound; the node
  returned to `healthy` two minutes later. Correct stale-inventory behaviour,
  nothing to change.

Raw lab artifacts (CP DB dumps, lease polls, export polls, agent cache polls,
journals, stord witness files, task details) live in the lab workspace outside
the repository; the table above and the sections below are the committed
record.

## Final review wave: deep correctness review + lab findings (2026-12-11)

A full correctness/security re-read of the lease implementation against D-CL1,
contract §4, and the agent composition found two defects that the unit suites
missed, plus the D1/D4 findings above. Both defects were reproduced by a test
that fails on the old code before the fix.

- **Blocker — a core-native restart dropped every durable fence.**
  `load_core_native_cache` rebuilt the cache from the persisted file but did not
  restore `lease_fenced_vms`, and the native composition's fence oracle was
  built without the dedicated lease-hint path. After an agent restart on a
  core-native box, an enforcement pause was still marked in the CP but the
  local fence was gone, so the desired-state poller could start a VM whose
  writer had been fenced by D-CL1 rule 3. Fixed by restoring the persisted
  fences on load and pointing the native oracle at the same hint file the
  manager uses.
- **High — sequential renewal under a whole-tick deadline starved later
  volumes.** `tick` renewed volumes one at a time inside a single 5 s
  supervisor deadline; the lease client also held its `Mutex<Option<Client>>`
  across each RPC. One blackholed volume consumed the whole budget, so the
  volumes after it never reached their `t_first_failure` writeback and never
  ran the pause → stop → `write_unfenced` ladder while the first volume did.
  Fixed by cloning the tonic client out of the lock (RPCs run concurrently on
  the multiplexed channel), renewing every volume as an independent future
  under a per-volume `LEASE_VOLUME_STEP_TIMEOUT` (6 s, itself over the 4 s
  `LEASE_RPC_TIMEOUT`), and keeping the 8 s batch deadline as a hang guard that
  no longer decides any volume's outcome. A step that does hit its deadline
  commits the failure episode instead of dropping it.
- **Medium/D1 — the witness release had no export identity.** `LeaseRecordHint`
  now persists the locator `options`, `grant_for_open_with_options` records
  them at every production open (create, attach, reconcile re-attach, Core
  resource seam), and `LeaseWitnessReleaser::release` /
  `StordClient::release_volume_lease` forward them, so stord can locate
  `<mount>/.chv/leases/<id>.lease`. `grant_for_open` remains as the empty-options
  form for tests.
- **D4 — create release reasons.** `REASON_CREATE_PROVISIONING_COMPLETE` /
  `REASON_CREATE_PROVISIONING_FAILED` replace the borrowed
  `volume_delete` reason on the create close and its two unwind paths.

| Test | Proves |
|---|---|
| `chv-agent::tests::core_native_restart_keeps_the_fence_the_core_executor_honours` | the fence survives a core-native reload and the native oracle refuses the poller's start (fails on the pre-fix load) |
| `chv-agent::tests::core_native_loads_persisted_lease_hints_from_the_dedicated_file` | the native composition reads hints from the same file the manager writes |
| `chv-agent-core::volume_lease_renewal::tests::a_hung_renewal_does_not_starve_a_later_volume_of_its_failure_episode` | one hanging volume does not prevent a second volume's failure episode and enforcement dispatch (fails on the sequential tick) |
| `chv-agent-core::volume_lease_renewal::tests::supervisor_commits_a_hung_volume_step_then_pauses_on_a_later_tick` | a step cut by its own deadline still commits `t_first_failure` and pauses at `t_self_pause` |
| `chv-agent-core::volume_lease_client::tests::witness_release_carries_the_export_identity_persisted_with_the_grant` | the release presents the exact `nfs_mount_path`/`nfs_fsid`/`image_type`/`migratable` options recorded with the grant |
| `chv-agent-core::agent_server::tests::create_volume_nfs_open_carries_the_exact_committed_grant`, `standalone_nfs_create_attach_detach_returns_authority_to_the_cluster` | create completion releases with the create reason, not `volume_delete` |

| Command | Result |
|---|---|
| `cargo nextest run -p chv-agent-core --lib --no-fail-fast` | 603 passed, 1 skipped |
| `cargo nextest run -p chv-agent --bin chv-agent core_native --no-fail-fast` | 9 passed |
| `cargo clippy -p chv-agent-core -p chv-agent --all-targets -- -D warnings` | clean |

## W2 completion slice (2026-12-12)

This slice closes the E07 items that were still open after the two-node lab
lane. It is unit/hermetic verification only; the 3-node NFS lane remains
pending.

- **Core-managed attach/detach**: `AttachVolume`/`DetachVolume` now travel
  through the same durable authority/journal as every other mutation
  (`legacy_core_adapter` → `MutationCommand` → `desired_state` → store →
  runtime effector). The runtime acquires the write lease before the stord
  open, hot-plugs with `vm.add-disk`, persists the disk into `vm-config.json`
  for respawn, and on detach removes the device, detaches, closes, and
  releases. A failed hot-plug unwinds the open; a VMM that cannot be inspected
  is a terminal error, never a blind second add. The legacy path is unchanged;
  force-detach is refused in Core mode.
- **Buffered-I/O fail-closed (#869)**: `NodeCache::buffered_nfs_volumes`
  returns `BufferedNfsSpecError` for an absent, non-UTF-8, or malformed applied
  fragment. The source migration guard refuses
  `MIGRATION_DISK_SPEC_UNRESOLVED` instead of admitting an unprovable disk.
- **`NFS_UID_MISMATCH`**: the placement gate compares every fresh eligible
  node's probe `uid`/`gid`; divergence is `AccessDenied` (403 at the BFF).
  Absent identities are compatible so a mixed-version fleet is not stranded.
- **WebUI/CLI**: `nfs` is a selectable volume-create class and `chvctl volume`
  / `chvctl vm` help lists it.
- **Operator reconciliation**: an admin-only
  `POST /admin/volumes/:id/lease/force-release` (and
  `chvctl volume force-release-lease`) clears only `suspect`/`fenced` rows,
  requires the observed holder + epoch, a second confirmation re-typing the
  holder (and, for `suspect`, echoing its recorded `violation_reason`), and a
  non-empty reason, records `operator-force-release: …` as durable evidence,
  and refuses a healthy `held` row. It is an attestation, not proof the old
  holder is dead: a partitioned holder can keep writing until its renewal
  ladder self-pauses.
- **Deferred at this slice; since implemented**: portable `export_ref`
  registry/resolver (#893) — see §“Portable export registry/resolver (E07,
  #893)”.

### Hermetic single-node NFS harness

All tests run in-process over a temp-directory "export"; no `#[ignore]`, no
network, no real NFS server. The cross-host 3-node lane is not claimed.

| Scenario | Test |
|---|---|
| no-grant open refused before creating/writing the witness | `chv-stord-core::handlers::tests::nfs_open_without_a_grant_is_refused_before_creating_anything` |
| witness epoch fence (stale/open-lower epoch refused, no reopen) | `handlers::tests::nfs_open_at_a_lower_epoch_is_fenced_and_does_not_reopen` |
| destroy under a held witness (even with no session row) refused | `handlers::tests::nfs_destroy_refuses_a_held_witness_with_no_session_row` |
| destroy after a released witness permitted | `handlers::tests::nfs_destroy_allows_a_released_witness_with_no_session_row` |
| detach release → next epoch opens | `handlers::tests::nfs_open_after_detach_release_succeeds_at_the_next_epoch` |
| CP-unreachable acquire fails the open closed before stord | `chv-agent-core::resources::tests::nfs_open_with_an_unreachable_cp_is_refused_before_stord` |
| renewal → pause → stop → `write_unfenced` | `chv-agent-core::volume_lease_renewal::tests::unconfirmed_pause_and_stop_reports_write_unfenced_and_retries`, `unconfirmed_pause_and_stop_records_an_unfenced_fence` |
| witness identity regression (different `fsid`) refused | `handlers::tests::nfs_open_refuses_a_witness_with_a_different_export_identity` |

### Commands and results (this slice)

| Command | Result |
|---|---|
| `cargo test -p cellhv-core-types -p cellhv-core-store -p cellhv-core-operations -p cellhv-nodecache-migration` | all pass |
| `cargo test -p chv-agent-core` | 675 passed, 1 ignored (pre-existing) |
| `cargo test -p chv-stord-core` | all pass (9 NFS/witness tests) |
| `cargo test -p chv-controlplane-store` | 324 passed |
| `cargo test -p chv-controlplane-service --lib` | 880 passed, 6 ignored (pre-existing) |
| `cargo test -p chv-webui-bff -p chvctl -p chv-hypervisor-api` | all pass |
| `cargo test -p chv-agent-runtime-ch` | 134 passed, 13 failed — **environment**: the `linux_observation`/`process` tests require a trusted (non-world-writable) directory chain; this worktree is under `/tmp` (mode `1777`), so `require_trusted_directory` returns `UnsafePath` before the test body. Not a diff regression; CI runs from a trusted workspace. The new hotplug test passes. |
| `cargo fmt --all --check` | clean |

## Second independent re-review fixes (2026-12-12)

Hermetic unit/integration fixes only; no multi-host lane was added or claimed.
The confirmed-sound lease/epoch/witness design is unchanged.

- **B2 — the live hot-plug body carries O_DIRECT.** The `vm.add-disk`
  request body was built inline and omitted `direct`, so a migratable NFS disk
  was opened buffered while the Core projection (and the migration preflight)
  said `direct=true`. Body construction now lives in one
  `add_disk_body` helper that emits `"direct": true` when
  `AddDiskParams.direct` is set; a buffered caller keeps the pre-B2 key set
  (Cloud Hypervisor treats an absent `direct` as false). Proved by
  `chv-agent-runtime-ch::process::tests::live_add_disk_body_carries_direct`
  (serialized body), with
  `chv-agent-runtime-ch::core_runtime_test::migratable_attach_carries_direct_to_the_adapter`
  still pinning the adapter seam.
- **B1 — a redispatch replays the journaled expected version.** The legacy
  adapter read the live VM version for the idempotency fingerprint. After a
  first accept bumped the version `V → V+1`, a redispatch of the same
  operation id hashed a different fingerprint, was refused
  `IdempotencyConflict`/`AGENT_REJECTED`, and could end `DISPATCH_FAILED`.
  `legacy_expected_core_version` now derives the journaled Core operation id
  and reuses its recorded `expected_vm_version`; only a first arrival reads the
  live version, and a genuinely different payload still conflicts because the
  fingerprint covers the command. Applied to start/stop/reboot/delete and
  attach/detach. Proved by
  `chv-agent-core::agent_server::tests::core_managed_attach_redispatch_replays_instead_of_conflicting`
  (accept once, version bumps, same operation id/key replays `ok` without a
  second execution).
- **Major 3 — topology convergence after a terminal executor failure.** The
  accept path advances the durable desired topology before execution, so a
  terminal failure used to make a fresh retry fail as "already attached"/"not
  attached". `desired_state` now treats an *identical* attachment as an
  idempotent version bump and a detach of a *missing* attachment as an
  idempotent no-op; a different spec under the same id or a second id for the
  same backing volume still conflicts. Proved by
  `cellhv-core-operations::tests::terminal_attach_or_detach_failure_then_retry_converges`
  and the updated
  `volume_attach_detach_build_the_next_topology_through_the_journal`.
- **Major 4 — every terminal attach/detach path reverts, atomically, and
  restores the prior attachment.** The accept-time optimistic write is now
  reverted on the retry-exhaustion `DISPATCH_FAILED` path, the pre-dispatch
  `NODE_REMOVED` path, the node-removal transaction that fails queued
  attach/detach rows, the agent-ack `!ok` path, and the first-dispatch
  `UNSUPPORTED_BY_AGENT` fast-fail. The status write and the
  generation-CAS'd revert commit in one store transaction
  (`OperationRepository::complete_volume_topology_failure`, and the removal
  transaction for queued rows), so a failed status write cannot leave a
  redispatched row behind an already-reverted topology. Attach accept records
  the prior attachment as `prev=` in the operation correlation, so a failed
  attach-to-B restores A instead of clearing it; one parser
  (`volume_topology_revert_target`) serves every call site. Proved by
  `chv-controlplane-service::orchestrator::tests::terminal_attach_failure_restores_the_prior_attachment_atomically`,
  `node_removed_before_dispatch_reverts_the_attach_topology`,
  `dispatch_failed_after_retries_reverts_the_attach_topology`,
  `chv-controlplane-store::tests::tombstone_node_reverts_a_queued_attach_topology`,
  and the existing detach/stale-generation tests.
- **Minors.** `persist_disk_for_next_boot` writes the `vm.create` payload via a
  same-directory temp file + fsync + rename (preserving the existing mode), so
  a stopped-VM attach's only durable effect cannot be torn; comments no longer
  call the executor-terminal `RuntimeUnavailable` "retryable"; the post-submit
  journal wait polls with 25 ms → 500 ms backoff instead of a fixed 50 ms; and
  the indeterminate-liveness and persist-failure arms have tests
  (`indeterminate_vm_probe_fails_closed_and_unwinds_the_attach`,
  `persist_for_next_boot_failure_fails_and_unwinds_the_attach`).

## Three-host nested-KVM NFS lane (2026-12-12)

**Lab-only, not qualification.** One control plane plus two enrolled
hypervisor agents over a single real NFSv4.2 export, on the nested-KVM lab.
The guest image panics on boot, so this lane makes **no guest data-plane or
guest-boot claim**; it proves control-plane/agent/stord/VMM plumbing and the
single-export lease/witness behaviour.

### Environment and artifacts

| Role | Host | Address | Authority mode during the lane | Version |
|---|---|---|---|---|
| control plane + BFF | node2 | `192.168.122.12` | — | `0.4.0` (commit `1d9f56a5`) |
| agent + stord + nwd + hypervisor | node1 | `192.168.122.11` | `legacy` for create/delete, `core-managed` for attach/detach | `0.4.0` (commit `1d9f56a5`) |
| agent + stord + nwd + hypervisor | node3 | `192.168.122.13` | same | `0.4.0` (commit `1d9f56a5`) |

- Packages built from `main` `1d9f56a5` as `0.4.0~snapshot.1d9f56a5` and
  installed with `dpkg -i` (existing configs preserved by
  `config|noreplace`; all services restarted cleanly):

  | Package | SHA-256 |
  |---|---|
  | `chv-controlplane_0.4.0.snapshot.1d9f56a5_amd64.deb` | `b12ebb49214a5dbda8fb339bf9486afe814d9976b88bf3732ddfe445ae9b5f98` |
  | `chv-node_0.4.0.snapshot.1d9f56a5_amd64.deb` | `bc44b84562c4bcbf070fa7f37de315fec500d7e4cf7f960622190ea073239435` |
  | `chvctl_0.4.0.snapshot.1d9f56a5_amd64.deb` | `aa57598eaa2f25a7292a9e285f9357fb93a0a8326b77429df6de1da56dc6421c` |
  | `chv-monitor-agent_0.4.0.snapshot.1d9f56a5_amd64.deb` | `d12083c2a87724960c571d9f502bc56054ce49a16fea328dbe6c97a507a83fb1` |

- Export: `/srv/chv-shared` on `192.168.123.1`, exported to
  `192.168.123.0/24`, mounted on **all three** hosts at `/mnt/chv-shared` as
  `nfs4 (rw,relatime,vers=4.2,rsize=1048576,wsize=1048576,hard,proto=tcp,sec=sys)`.
- The CP's NFS probe reported `status=ok`, `writable=1`, `sparse_capable=1`
  for node1 and node3 with the same `export_fsid`.

### Lane design and the legacy/core-managed boundary

The standalone-volume control plane surface (`POST /v1/volumes` + the
`legacy`-mode stord path) is the only path that creates a bare `nfs` volume
today; core-managed owns VM attach/detach. The lane therefore crossed the
boundary explicitly and recorded each side:

1. **`legacy`** on node1/node3: create the standalone NFS volume.
2. **`core-managed`**: start the pre-existing VM and attach/detach the volume
   through `POST /v1/volumes/mutate`.
3. **`legacy`**: delete the (detached) standalone volume.
4. Back to **`core-managed`**.

What this proves: the volume is one file on one export, visible identically
from three hosts; the lease/witness authority is the control plane; the
core-managed attach/detach path hot-plugs, persists, releases, and removes the
device. What it does **not** prove: a create/attach/detach/delete sequence
entirely inside one authority mode, cross-host attach of the same volume, or
any guest I/O.

### Step 1 — legacy create

```console
$ chvctl --server http://127.0.0.1:8080 volume create e07nfs \
    --node node1 --size 1G --storage-class nfs
```

- Volume `f175b6f51cc88b907ec87f65b60330bc`, `display_name=e07nfs`,
  `node_id=node1`, `storage_class=nfs`, `volume_kind=data`,
  `image_type=raw`, `migratable=1`, `capacity_bytes=1073741824`.
- CP `CreateVolume` operation `Succeeded`.
- Backing file `/mnt/chv-shared/<id>.img`, 1 GiB apparent size, sparse on the
  export (`ls -ls` allocated only a few KiB).
- Node1 wrote `e07-marker` at offset 4096; the same 10 bytes read back on
  **node1, node2, and node3**, so all three hosts see one file, not three
  local copies.
- The create acquired lease epoch 1 and released it with
  `create_provisioning_complete`. The CP row records
  `state=held, released_unix_ms=…, release_reason=create_provisioning_complete`;
  the witness file records `state=released`. This is the implemented
  semantics, not a bug: `volume_lease.state` is the grant state, and release
  is expressed by `released_unix_ms` + `release_reason` (see
  `chv-controlplane-store::volume_lease`), while the stord witness file flips
  to `released` (`lease_witness`).

### Step 2 — core-managed attach

After flipping node1/node3 back to `core-managed` (CP inventory confirmed),
`e04vm3` (`40bc280d17b34ff1dacf7fbc9105140a`) was started; `StartVm`
`succeeded`. This is a VMM-liveness fact only — the guest image panics, so
nothing below claims guest boot.

```console
$ POST /v1/volumes/mutate
  {"volume_id":"f175b6f51cc88b907ec87f65b60330bc",
   "action":"attach",
   "vm_id":"40bc280d17b34ff1dacf7fbc9105140a"}
```

| Check | Observed |
|---|---|
| CP operation | `AttachVolume Succeeded`, `retry_count=0` |
| CP desired state | `attached_vm_id` = the VM, `desired_generation=1797108426042` |
| Agent Core | `attach_volume: succeeded`; request carried `backend_class=nfs`, `direct=true`, `image_type=raw`, `nfs_mount_path=/mnt/chv-shared`, `size_bytes=null` |
| CP lease | `lease_id=2, epoch=2, owner=node1`, live |
| Witness | `state=held, epoch=2, owner_node=node1` |
| Persisted config | `vm-config.json` disk: `{"direct":true,"id":"<vol>","image_type":"Raw","path":"/mnt/chv-shared/<vol>.img"}` |
| Live VMM | `vm.info` disk: `direct:true, sparse:true, image_type:"Raw", lock_granularity:"ByteRange"` |

Cloud Hypervisor's stderr at the hot-add confirms the device reached the VMM
and records the sparse mismatch below; the other defects found in this
sequence are listed in “Findings from the lane” (three filed as
#949/#950/#951, plus the zero-fsid observation):

```text
WARN  -- sparse=on requested but backend does not support sparse operations
WARN  -- DEPRECATION: auto-detection of disk image type is deprecated ...
WARN  -- No image_type specified - detected as raw ...
WARN  -- Autodetected raw image type. Disabling sector 0 writes.
```

The first line is an NFS/CH capability mismatch: the attach spec requests
sparse, the export/backend cannot do sparse operations, and CH proceeds with a
warning. The file is still sparse at the filesystem level (it was created by
truncation and only the marker page is allocated). This is recorded, not
claimed as sparse-device support.

### Step 3 — core-managed detach

```console
$ POST /v1/volumes/mutate  {"volume_id":"…","action":"detach","vm_id":"…"}
```

| Check | Observed |
|---|---|
| CP operation | `DetachVolume Succeeded` |
| CP desired state | `attached_vm_id` cleared |
| Agent Core | `detach_volume: succeeded` |
| CP lease 2 | `released_unix_ms` set, `release_reason=vm_delete` |
| Witness | `state=released, epoch=2` |
| Persisted config | no occurrence of the volume id |
| Live VMM | disk id no longer in `vm.info` |

The detach-specific behaviour is correct, but `release_reason` is
`vm_delete` for a plain detach (see finding 1).

Between this detach and the delete the lane had to clear the false
attachment created by #949, which is why the retained witness ends at epoch 4
rather than epoch 2: a failed re-attach acquired epoch 3 and released it on
the failure, and after a VM stop/start the successful re-attach acquired
epoch 4, which the final successful detach
(`DetachVolume-c349e1d911f82c2d3e1971a090d0af49`) released.

### Step 4 — delete (boundary back to legacy)

After detaching, node1/node3 were flipped to `legacy` again and:

```console
$ chvctl --server http://127.0.0.1:8080 volume delete f175b6f51cc88b907ec87f65b60330bc
```

- Task `4cd1d82c97a1bd9d4684ed2782fbe631` `Succeeded`.
- `/mnt/chv-shared/<id>.img` is gone on **all three** hosts.
- CP `volume_observed_state.runtime_status=Deleted`; the `volumes` row is
  retained (there is no `deleted_at` column — deletion is observed state, not
  row removal) and `volume_lease` has zero unreleased rows.
- The witness file **survives** at `.chv/leases/<id>.lease` on all three
  hosts in `state=released` (last epoch 4). This is by design
  (`lease_witness` keeps the file for forensics; it is never deleted), so its
  presence after a successful destroy is expected.

### Findings from the lane

1. **#949 — detach is not idempotent; re-attach on the same running VM fails
   at the VMM device id; the failed retry reverts the CP topology.**
   A repeated detach is accepted, then `DetachVolume Failed / INTERNAL`
   (Core `detach_volume failed`, `{"code":"INTERNAL"}`); CH logs
   `DeviceManager(UnknownDeviceId("<vol>"))`. The failed-detach path then
   restores `volume_desired_state.attached_vm_id` although the device is gone,
   which makes delete refuse (`there is no force delete`). Re-attaching to the
   still-running VM fails `ATTACH_DISK_NOT_APPLIED` with CH
   `DeviceManager(IdentifierNotUnique("<vol>"))` (the VMM retains removed
   device ids) and keeps the false attachment. Stop+start of the VM resets the
   device namespace and the cycle then completes. Also recorded there: a plain
   detach releases with `release_reason=vm_delete`.
2. **#950 — the live `vm.add-disk` body omits `image_type`.** CH autodetects
   (deprecated) and logs `Disabling sector 0 writes`, i.e. a guest partition
   table write on this data volume is silently blocked. The spec already
   carries `image_type`; only the live hot-add request drops it.
3. **#951 — the fixed 20 s Core-terminal wait is reported as a retryable
   `AGENT_REJECTED`.** While the agent serialized a graceful stop/start, the
   same re-attach sat `accepted` past 20 s; the CP wrote
   `RetryPending / AGENT_REJECTED` with the "did not reach a terminal state
   within 20s" message, then converged to `Succeeded` (`retry_count=1`) when
   the Core row finished. No duplicate device was added.
4. **Export identity is a zero fsid on this kernel.** `stat -f` reports
   `f_fsid = 0` for the NFSv4.2 mount, so every grant/witness carries
   `export_fsid=0000000000000000`. The witness `NFS_EXPORT_IDENTITY_MISMATCH`
   check therefore compares equal for any NFSv4 export with the same
   zero/unknown fsid. This does not break the single-export lane (all hosts
   see the same file), but it means the witness fsid check is vacuous here.
   The later portable `export_ref` registry/resolver (#893) binds a volume to
   the canonical `(server, export_path)` identity rather than relying on fsid
   alone; it proves canonical identity linkage, not dataset/fsid lineage, and
   this lane predates it.

### What this lane does and does not establish

| Statement | Status |
|---|---|
| One raw `nfs` data volume is one file on one export, readable identically from three hosts | **lab-observed** |
| Create/destroy work in `legacy`; hot attach/detach work in `core-managed`; the boundary was crossed explicitly | **lab-observed** |
| Attach acquires/witnesses the lease and detach releases it; `direct=true` reaches both the persisted config and the live VMM | **lab-observed** |
| `nfs` attach/detach is idempotent and a re-attach on a running VM works | **no — #949** |
| The live disk is opened with an explicit image type and is fully writable including sector 0 | **no — #950** |
| Export identity is strongly bound (nonzero/portable) | **not lab-verified** — this lane observed zero fsid and predates #893; the portable `export_ref` registry/resolver is implemented and unit/integration-tested, but no cross-host/different-mount-path runtime lane has exercised it, and `export_ref` does not prove dataset/fsid lineage |
| Guest boot, guest I/O, or data-plane connectivity | **not tested; guest image panics** |
| Cross-host attach of the same volume, acquire race, NFS disconnect/`ESTALE`/`ENOSPC` | **not tested** |

## Portable export registry/resolver (E07, #893)

**Implemented and unit/integration/hermetic verified.** This slice is not yet
exercised in a cross-host or different-mount-path nested-KVM lane; the two lab
lanes above predate it and used one export mounted at the same absolute path
on every host.

- **Migration** `cmd/chv-controlplane/migrations/0101_portable_exports.sql`:
  adds the admin-owned `exports` table (stable `export_id`, canonical
  `server`/`export_path` with a unique pair, informational `mount_path`,
  policy fields, `enabled`, `overcommit_ratio`) and nullable additive
  `volumes.export_ref` (not backfilled; `NULL` keeps the legacy per-node
  mount-path dispatch unchanged). It also recreates the shared `live_volumes`
  view to include `export_ref` and keep excluding volumes whose `DeleteVolume`
  operation reached terminal `Succeeded`.
- **Store** `chv-controlplane-store::StorageExportRepository`
  (`crates/chv-controlplane-store/src/storage_exports.rs`): normalizes the
  canonical identity (case-insensitive server, trailing-slash normalization)
  and keeps `(server, export_path)` immutable for an `export_id` (replace with
  a different/duplicate canonical identity is `StoreError::Conflict`/409).
  Registry mutations commit their audit-outbox row in the same `BEGIN
  IMMEDIATE` transaction (`create_with_audit` / `replace_with_audit` /
  `delete_with_audit`). Delete is refused while any live volume references
  the export; when only terminal `Succeeded` `DeleteVolume` tombstones remain,
  retirement clears their `export_ref` and deletes the registry row in one
  transaction while retaining the historical volume rows.
- **Resolver modes** `ExportResolveMode::{Placement, Cleanup}`: resolution
  matches the target node's fresh `node_nfs_mounts` observation by canonical
  `server:/export` identity, ignoring the registry's informational
  `mount_path`. Placement (volume create, VM create, attach, VM-spec start)
  requires `enabled = true`; cleanup (detach, delete) resolves existing
  durable linkage even when the export is disabled. Both modes still fail
  closed on unknown export, ambiguous canonical identity, missing/stale/
  ineligible/unadvertised-`nfs` facts, a different observed identity
  (`NFS_EXPORT_UNMOUNTED`), and UID/GID divergence (`NFS_UID_MISMATCH`).
  `export_ref` proves canonical `(server, export_path)` identity linkage
  only, not dataset/fsid lineage. The resolver deliberately ignores the
  registry's informational `mount_path` and each node's observed `fsid`; a
  per-node fsid change or `fsid=0` remains a stord/witness exact-fsid fence
  concern, and zero fsid cannot distinguish a same-zero rebuild (§9.6/§9.8).
- **Admin API** (under the router's admin middleware):
  `GET`/`POST /admin/storage/exports` and
  `GET`/`PUT`/`PATCH`/`DELETE /admin/storage/exports/:export_id`. It validates
  and normalizes input, refuses immutable id/canonical-identity changes (409)
  and deletes with live volume references (409), retires tombstone-only
  references, returns 404 for absent updates/deletes, and couples audit
  evidence (`success`/201 create, `success`/200 replace/delete; refusals and
  no-ops enqueue nothing).
- **Volume linkage and gates**: `export_ref` is optional on NFS volume-create
  and VM-create payloads (blank/null means legacy unlinked; non-NFS with
  `export_ref` is refused) and is stored on `volumes`. BFF volume create and
  VM create resolve it in placement mode before journaling (VM create uses
  the transaction connection); BFF attach resolves placement on the dispatch
  node; BFF detach resolves cleanup on the attachment node; BFF delete
  resolves cleanup on the volume node on the existing transaction connection
  (avoiding single-connection pool deadlock). Lifecycle accept refuses linked
  attach (placement), detach (cleanup), and `StartVm` of attached linked NFS
  disks (placement) before journaling. Orchestrator dispatch re-resolves
  create/attach/VM-spec in placement mode and detach/delete in cleanup mode
  before calling the agent. Refusal mapping at the BFF/lifecycle surface:
  unknown/disabled placement 400, UID mismatch 403, ambiguous identity 409
  `NFS_EXPORT_IDENTITY_MISMATCH`, stale/unmounted/unavailable facts 503, and
  store failure 500.

### Tests that prove the slice

| Test | Proves |
|---|---|
| `chv-controlplane-store::storage_exports::tests::registry_crud_normalizes_canonical_identity` | canonical normalization, create/get/list/replace/delete |
| `chv-controlplane-store::storage_exports::tests::replace_refuses_canonical_identity_change_while_referenced` | immutable canonical identity; conflict does not mutate |
| `chv-controlplane-store::storage_exports::tests::registry_audit_rows_are_coupled_to_the_mutation` / `registry_audit_commit_failure_rolls_back_the_mutation` | audit outbox commits/rolls back with registry changes |
| `chv-controlplane-store::storage_exports::tests::resolver_uses_canonical_identity_not_mount_path` / `resolver_ignores_fsid_and_does_not_claim_dataset_lineage` / `resolver_preserves_uid_mismatch_across_mount_paths` | identity resolution ignores mount path and per-node fsid, preserves UID isolation, and does not claim dataset lineage |
| `chv-controlplane-store::storage_exports::tests::resolver_refuses_unknown_disabled_wrong_and_ambiguous_exports` / `resolver_fails_closed_on_ambiguous_canonical_identity` | registry/identity fail-closed gates |
| `chv-controlplane-store::storage_exports::tests::resolver_refuses_missing_mount_report` / `resolver_refuses_stale_facts` / `resolver_refuses_ineligible_mount_status` / `resolver_refuses_missing_advertised_nfs_class` | freshness, eligibility, and advertised-class gates |
| `chv-controlplane-store::storage_exports::tests::delete_refuses_a_still_referenced_export` | live volume reference refuses delete |
| `chv-controlplane-store::storage_exports::tests::cleanup_mode_allows_disabled_export_but_preserves_all_safety_gates` | cleanup allows disabled export but retains every identity/freshness/eligibility/UID/class gate |
| `chv-controlplane-store::storage_exports::tests::delete_retires_export_after_terminal_volume_delete_tombstones` / `delete_audit_failure_rolls_back_tombstone_release_and_export_delete` | tombstone-only retirement and atomic audit coupling |
| `chv-controlplane-service::tests::admin_storage_exports_crud_is_admin_only_normalized_and_audited` / `admin_storage_export_create_audit_failure_rolls_back_export` | admin-only CRUD, immutable identity, live-refusal, tombstone retirement, audit coupling |
| `chv-controlplane-service::tests::lifecycle_attach_linked_export_accepts_resolved_identity` / `lifecycle_attach_linked_export_refuses_exact_mappings_before_accept` | lifecycle attach resolves placement and refuses before accept with exact 400/403/409/503/500 mappings |
| `chv-controlplane-service::tests::lifecycle_detach_linked_export_cleanup_allows_disabled` / `lifecycle_detach_linked_export_refuses_exact_mappings_before_accept` / `lifecycle_start_vm_linked_export_requires_placement` | cleanup detach after disable, fail-closed detach, and placement `StartVm` gate before journaling |
| `chv-controlplane-service::orchestrator::tests::create_volume_linked_export_uses_node_mount_identity` / `attach_volume_linked_export_uses_node_mount_identity` / `build_agent_vm_spec_linked_nfs_uses_node_mount_identity` | dispatch uses the resolver identity rather than the registry mount path |
| `chv-controlplane-service::orchestrator::tests::detach_volume_linked_export_refuses_before_dispatch_when_unresolvable` / `delete_volume_linked_export_refuses_before_dispatch_when_unresolvable` | unresolved linked cleanup refuses before agent dispatch |
| `chv-controlplane-service::orchestrator::tests::detach_volume_linked_export_allows_disabled_export_with_matching_identity` / `delete_volume_linked_export_allows_disabled_export_with_matching_identity` | cleanup after disable at dispatch |
| `chv-controlplane-service::orchestrator::tests::detach_volume_linked_export_refuses_ambiguous_identity_before_dispatch` / `create_volume_linked_export_refuses_after_disable_before_dispatch` / `attach_volume_linked_export_refuses_after_disable_before_dispatch` / `build_agent_vm_spec_linked_nfs_refuses_after_disable` | ambiguity and new-placement refusal after disable |
| `chv-controlplane-service::bff_mutations::tests::mutate_volume_linked_attach_uses_export_ref_and_maps_refusals` / `mutate_volume_linked_detach_allows_disabled_and_maps_refusals` | BFF volume mutation linked resolution and exact mappings |
| `chv-webui-bff::volume_create_route::*` linked-export tests (`nfs_export_ref_links_volume_and_ignores_registry_mount_path`, `ambiguous_export_identity_is_conflict_with_zero_journaling`, `linked_export_ignores_unrelated_same_path_uid_mismatch`, `nfs_export_ref_refuses_unknown_disabled_and_non_nfs_with_zero_journaling`) | volume-create linkage, ambiguity isolation, and zero journaling on refusal |
| `chv-webui-bff::vm_create_storage_class::*` linked-export tests (`vm_create_nfs_export_ref_persists_linkage_and_ignores_registry_mount_path`, `vm_create_linked_export_ignores_unrelated_same_path_uid_mismatch`, `vm_create_nfs_export_ref_refuses_unknown_disabled_and_non_nfs`) | VM boot-volume linkage, ambiguity isolation, and refusals |
| `chv-webui-bff::volume_delete_route::linked_nfs_delete_allows_disabled_export_and_retires_after_tombstone` / `linked_nfs_delete_fails_closed_on_unknown_ambiguous_stale_uid_and_store_errors` | disabled cleanup without single-connection deadlock, exact delete refusals with zero journaling, and tombstone retirement |

### Commands and results (this slice)

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `python3 -B -m unittest tests/test_migrations_immutable.py -v` | 15 tests OK |
| `cargo test -p chv-controlplane-store storage_exports` | 18 passed |
| `cargo test -p chv-controlplane-service --lib linked` | 18 passed |
| `cargo test -p chv-controlplane-service --lib lifecycle_` | 34 passed, 1 ignored (pre-existing real-NetBox qualification test) |
| `cargo test -p chv-controlplane-service --lib bff_mutations::tests` | 23 passed |
| `cargo test -p chv-controlplane-service --lib 'tests::admin_storage_exports_crud'` | 1 passed |
| `cargo test -p chv-webui-bff --test volume_create_route` | 27 passed |
| `cargo test -p chv-webui-bff --test volume_delete_route` | 31 passed |
| `cargo clippy -p chv-controlplane-store -p chv-controlplane-service -p chv-webui-bff --all-targets -- -D warnings` | clean |

### P5-C1 audit completion (2026-12-20)

Audited the #1099 registry/resolver integration across attach/detach/placement/
cleanup (store resolver, BFF volume/VM routes, lifecycle accept, orchestrator
dispatch, and the linked WebUI tests) against the P5-C1 acceptance criteria.
The integration was already present end-to-end; no functional integration gap
was found. This audit added deterministic coverage for the remaining
identity/expiry boundaries and fixed stale docs/comments (operator
force-release, attach/detach lease gating, new registry/force-release refusal
names, and the resolver fsid/dataset-lineage boundary). This is
unit/integration/hermetic verification only; no nested-KVM 3-host,
cross-host/different-mount-path runtime, 5-node, real multi-host lease race, or
real-VMM `write_unfenced` lane was run, and no qualification or production
claim is made.

| Test | Proves |
|---|---|
| `chv-controlplane-store::storage_exports::tests::resolver_ignores_fsid_and_does_not_claim_dataset_lineage` | two hosts with different absolute mount paths and different nonzero fsids resolve the same canonical `(server, export_path)`; a different canonical export is still `NFS_EXPORT_UNMOUNTED`; the resolver does not claim fsid/dataset lineage |
| `chv-stord-backends::local::tests::zero_fsid_is_accepted_but_only_fences_exact_equality` | `0000000000000000` is syntactically accepted and matches only exact zero; a different observation is `NFS_EXPORT_IDENTITY_MISMATCH`; zero cannot detect a same-zero rebuild |
| `chv-stord-core::lease_witness::tests::zero_fsid_matches_only_zero_and_cannot_detect_a_same_zero_rebuild` | a zero-fsid witness matches zero at a newer epoch and refuses a nonzero locator; pins the zero-fsid rebuild limitation |
| `chv-agent-core::volume_lease_renewal::tests::active_grant_past_ttl_with_unconfirmed_pause_and_stop_reports_write_unfenced` | a confirmed local open fails renewal past TTL, pause hangs, stop fails -> `write_unfenced` report, grant/hint retained, next tick retries the unfenced VM including stop timeout |
| `chv-controlplane-store::volume_lease::tests::two_nodes_race_and_exactly_one_wins` / `expiry_alone_never_transfers_authority` (existing) | SQLite two-node acquire race has exactly one winner; expiry alone transfers no authority |
| `chv-controlplane-store::volume_lease::tests::operator_force_release_clears_only_suspect_or_fenced_rows_with_evidence` / `chv-controlplane-service::tests::force_release_route_commits_outbox_replays_and_dispatches_exactly_once` / `force_release_route_rolls_back_when_outbox_enqueue_fails` / `chv-controlplane-service::api::leases::tests::force_release_requires_the_holder_to_be_retyped` / `suspect_force_release_requires_the_violation_reason_echo` (existing) | operator reconciliation clears only `suspect`/`fenced` with holder/epoch/confirmation/reason evidence, refuses healthy rows, and couples audit/outbox replay/rollback |

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `git diff --check` | clean |
| `python3 -B scripts/check-docs-links.py` | OK (16 files) |
| `cargo test -p chv-controlplane-store` | 507 passed, 0 failed |
| `cargo test -p chv-stord-backends` | 188 passed + 3 ignored (unit); 11 ignored (root-gated `lvm_real`) |
| `cargo test -p chv-stord-core` | 237 lib + 64 integration passed, 0 failed |
| `cargo test -p chv-agent-core` | 915 lib + 1 integration passed, 1 ignored (pre-existing real-NFS probe), 0 failed |
| `cargo test -p chv-controlplane-service` | 1260 lib + 28 integration passed, 6 ignored (pre-existing real-NetBox qualification tests), 0 failed |
| `cargo clippy -p chv-controlplane-store -p chv-stord-backends -p chv-stord-core -p chv-agent-core -p chv-controlplane-service --all-targets -- -D warnings` | clean |

## Not run

The lease **grant/epoch authority** (E07 items 3–4), the stord **export
witness**, the agent **acquire/release wiring**, the **renewal + self-pause
loop**, the **agent stop-after-unconfirmed-pause ladder including its
`write_unfenced` invocation**, and the **CP fail-closed `write_unfenced`
report** are implemented and unit/integration-tested. A real NFS export was
exercised on two nested-KVM nodes (above) and on the three-host lane above.
The portable `export_ref` registry/resolver (#893) is also implemented and
unit/integration-tested (§“Portable export registry/resolver (E07, #893)”),
but it has not been exercised in a cross-host or different-mount-path runtime
lane; E08 locator/copy/commit remains unimplemented. No 5-node KVM lane ran.
The lanes below remain open.

| Lane / item | Why | Owner |
|---|---|---|
| Multi-host acquire race over a real NFS export | the three-host lane ran attach/detach on node1 only and did not race; the SQLite/database race is what the suites prove | E07 / E13 |
| Cross-host/different-mount-path portable `export_ref` runtime lane | registry/resolver implemented and unit/integration-tested; the lab lanes predate #893 and mounted one export at the same absolute path on every host | E07 / E13 |
| Cross-host attach of the same volume (node1 then node3) | the lane proved shared visibility and the witness, not a second host opening the volume | E07 / E13 |
| Stop after an unconfirmed self-pause, and the agent's invocation of `write_unfenced` | implemented and unit-tested (pause → stop → report, including the restored-hint startup path); not exercised against a real VMM lane | E07 / E09 |
| `NFS_BUFFERED_IO_NOT_MIGRATABLE` / `MIGRATION_DISK_BUFFERED_IO` preflight over persisted config | implemented (#869 W2): the applied disk spec is inspected and a missing/malformed fragment is `MIGRATION_DISK_SPEC_UNRESOLVED`; not exercised in a live shared-storage migration lane | E09 |
| 5-node lane: simultaneous attach race, NFS disconnect during I/O, degraded health | no 5-node KVM + NFS lane here | E07 / E13 |
| Real `ENOSPC` fill and a real `ESTALE`/server-restart cycle | the mapping is unit-tested; the lab export is not sized to force it | E13 |
| Live migration on shared storage | E09 | E09 |

A single-kernel container run is not `MULTI-HOST-VERIFIED`; these lanes remain
open and this file makes no such claim.
