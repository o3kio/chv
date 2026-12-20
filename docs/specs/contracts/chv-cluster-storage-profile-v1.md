# CHV Cluster Storage Profile v1
**Status:** Proposed — 2026-12-08
**Consumers:** `chv-stord` (`crates/chv-stord-backends`, `crates/chv-stord-core`), `chv-agent-core`, `chv-controlplane-service` (placement, migration preflight, backup), `chvctl`, `chv-webui-bff` (volume detail), qualification harness
**Authority:** ADR-031 (shared-storage migration substrate), which amends ADR-004 (NFS removed from the blanket non-goal list) and records a time-boxed deviation from ADR-028's end state

## 1. Purpose and scope

This contract defines the interim `nfs` storage class: its mount profile, its
volume profile, its single-writer lease, its capacity/health reporting, and its
refusal behaviour. It is the storage substrate for shared-storage live
migration (`chv-live-migration-v1`).

In scope:

- the `nfs` class under the **existing** `legacy-stord` owner;
- mount validation and the same-export invariant; legacy/unlinked volumes
  retain the same-path invariant, while an E07-linked volume may use each
  host's actual mount path;
- raw-vs-qcow2 rules keyed on `migratable`;
- the single-writer lease and its epoch fencing;
- capacity and health reporting fields;
- the sunset condition.

Out of scope:

- a new storage owner. `storage_owner` stays `legacy-stord | volvisor`
  (`chv-volume-backend-v1` §3.1). **There is no third owner.** This contract
  adds a class, not an authority.
- Volvisor-backed shared filesystems, Ceph RBD, iSCSI, and any provider-managed
  mount lifecycle. v1 mounts are operator-provided.
- online local→NFS conversion. v1 uses an offline copy tool with documented
  downtime (`chv-volume-migration` work in E08).
- snapshot/clone/restore on NFS beyond what the existing stord primitives
  already do; backup semantics are `chv-backup-restore-v1`.

## 2. Normative terms

The key words **MUST**, **MUST NOT**, **SHOULD**, and **MAY** are normative.

| Term | Meaning |
|---|---|
| NFS export | The server-side filesystem exported to every host, identified by `server:/export` plus its `fsid`. |
| Mount profile | The operator-provided mount. Legacy/unlinked volumes use a fixed absolute path on every host; an E07-linked volume resolves each host's actual mount path. |
| Volume profile | The per-volume rules (`raw` vs `qcow2`, `migratable`, sparse allocation). |
| Lease | A CP-issued single-writer grant, committed in the CP database and mirrored to the export as a fence witness; it carries an epoch. |
| Epoch | A monotonic per-volume counter allocated by the CP; the fencing token. |
| Export identity | The tuple `(mount_source, fsid)`. Two hosts with different values are not sharing storage. |
| Degraded export | Mounted but failing health checks (I/O errors, stale handle, read-only remount). |

## 3. Wire/API shape

The class is reached through the existing stord surfaces; no new service is
introduced.

| Operation | Carrier | Change |
|---|---|---|
| open/create | `OpenVolumeRequest` (`proto/node/chv-stord-api.proto`) | `backend_class = "nfs"`; locator is the absolute path under the mount |
| attach/detach | `AttachVolumeToVm` / `DetachVolumeFromVm` | attach carries the validated `nfs` export block and opens the absolute `{mount_path}/{volume_id}.img` locator with the four locator options; detach releases the same absolute locator; lease acquisition precedes attach; a missing/malformed block, a relative/empty `mount_path`, or an `nfs` block on a non-`nfs` class is an in-band terminal refusal |
| resize | `ResizeVolumeRequest` | grow-only, as today |
| destroy | `DestroyVolumeRequest` | refuses while a live lease or session exists |
| health | `GetVolumeHealth` | adds export fields (§3.3) |
| lease | proposed `AcquireVolumeLease` / `ReleaseVolumeLease` / `GetVolumeLease` RPCs | new; generated code owns numbering |

Proto field names follow `BackendLocator { backend_class, locator, options }`
and `OpenVolumeResponse { export_kind, export_path }` as they exist. New
fields are additive.

### 3.1 Mount profile

| Property | Requirement |
|---|---|
| Protocol | NFS **v4.1 minimum**. v3 is a documented fallback only where v4.1 is unavailable, and MUST be recorded in the export health record. |
| Path | Legacy/unlinked volumes require the **same absolute path** on every host (e.g. `/mnt/chv-nfs`). An explicit `export_ref` may instead resolve the canonical export at each host's own path; the registry's `mount_path` is informational and is never a resolution input. |
| Export | The same `server:/export` on every host. A differing export is refused. |
| Access | Read-write. A read-only mount disables the class. |
| UID/GID | A consistent `chv` service UID/GID on every host, or a documented `anonuid`/`all_squash` posture. Root-squash surprises are a refusal, not a warning. |
| I/O mode | Migratable disks MUST be opened by Cloud Hypervisor with `direct=true` (O_DIRECT). Buffered I/O on a shared export is incoherent across hosts. `cache=none` is not an NFS mount option and MUST NOT be used as guidance. |
| Mount semantics | `hard` with a bounded `timeo`/`retrans`. `soft` is forbidden for volume exports because it can return `EIO` to a running guest. |
| Locking | NFS locking enabled where the server supports it; `nolock` is permitted only with the lease mechanism as the sole exclusion primitive, and MUST be recorded. |
| Durability | `fsync`/`fdatasync` semantics documented per backend; the backing file is opened and synced by stord, not by the guest filesystem. |
| MTU | Consistent with the storage network's validated MTU. |

Mount validation MUST verify: the path is a mountpoint; `fstype` is `nfs` or
`nfs4`; the mount is read-write; the export is reachable; the export identity
matches every other host's; and the `chv` user can create, rename, and delete
a probe file. Validation runs at agent startup and before the class is
advertised in inventory.

### 3.2 Volume profile

| `migratable` | Image type | Permitted | Notes |
|---|---|---|---|
| `true` | `raw` | **Required** | Sparse raw files preserve thin allocation at the filesystem level. |
| `true` | `qcow2` | **Refused** | Cloud Hypervisor image locking prevents a two-host open. |
| `false` | `raw` | Permitted | |
| `false` | `qcow2` | Permitted | Same-host only; not migratable. |

Supporting facts from the tree:

- `crates/chv-agent-runtime-ch/src/process.rs` sets `image_type` but never sets
  `_disable_image_lock`, so qcow2 is locked by Cloud Hypervisor.
- `crates/chv-stord-backends/src/local.rs` (`LocalFileBackend`, class
  `local-file`) already handles qcow2/raw lifecycle on any directory,
  including an NFS mount. The `nfs` class reuses those mechanics; it does not
  fork them.

Rules:

1. A `migratable=true` volume with a qcow2 image is refused at create with
   `NFS_WRONG_IMAGE_TYPE`. It is not silently converted.
2. All disks of a migratable VM, including the cloud-init seed disk, MUST live
   on the same `nfs` class and the same export. A local seed ISO makes the VM
   non-migratable.
3. `migratable` is durable and immutable while the VM is running. Changing it
   requires a stop.
4. Volume locator identity is the provider volume id plus a stable path
   mapping; the path is derived, never supplied by the guest.

### 3.3 Capacity and health reporting

`GetVolumeHealth` and the node inventory carry:

```json
{
  "volume_id": "vol-1",
  "export": {
    "mount_path": "/mnt/chv-nfs",
    "mount_source": "nas01.example:/exports/chv",
    "fstype": "nfs4",
    "nfs_version": "4.1",
    "fsid": "0x5f3a1c2b",
    "read_only": false,
    "total_bytes": 21990232555520,
    "free_bytes": 5497558138880,
    "observed_at": "2026-12-08T10:00:00Z"
  },
  "health": "healthy|degraded|unmounted|unknown",
  "lease": {"held_by": "node-a", "epoch": 12, "expires_at": "..."}
}
```

Rules: `free_bytes` is advisory for placement but **binding** for create
refusal when it is fresher than the freshness bound and below the requested
size. `health = unknown` MUST NOT be rendered as healthy. A stale observation
degrades to `unknown`.

## 4. Data model and invariants

1. `volumes.storage_class = 'nfs'`; `volumes.storage_owner = 'legacy-stord'`.
   Owner is never inferred from class.
2. New volume fields: `migratable`, `image_type`, `export_ref`, `lease_epoch`.
   `export_ref` is implemented as a nullable, indexed linkage to the E07
   admin-owned export registry (`server`, `export_path`, optional
   informational `mount_path`, NFS options/version, UID/GID, overcommit, and
   enabled state). Existing volumes remain NULL and are **not backfilled**;
   they keep the legacy per-node resolution behavior. A linked volume resolves
   through the target node's fresh `node_nfs_mounts` row by canonical
   `(server, export_path)` identity, never by requiring the registry and node
   mount paths to be equal. Placement (create/attach/VM-spec start) requires an
   enabled export; cleanup (detach/delete) may resolve a disabled export while
   retaining every identity, ambiguity, freshness, eligibility, UID/GID, and
   advertised-class gate. Unknown exports and ambiguous canonical identity
   fail closed in both modes. The canonical `(server, export_path)` identity is
   immutable for an existing `export_id`; changing it requires a new
   `export_id`. Delete is refused while any live volume still references the
   export; when only terminal `Succeeded` `DeleteVolume` tombstones remain,
   retirement clears their `export_ref` and deletes the registry row in one
   transaction while retaining the historical volume rows. The registry is
   managed only at
   `/admin/storage/exports`; it is not a `/v1/exports` tenant surface and has
   no UI/CLI in this increment. The E08 offline copy/commit flow reuses this
   `export_ref` linkage; the separate `storage_pool_ref` and
   `nfs:<export_id>/<relative>` relative locator remain **not implemented**.
3. A volume has at most one live **write** lease. The CP database is the only
   exclusion arbiter: the grant is a `volume_lease` row committed before it is
   returned, unique on `volume_id` among non-terminal rows. A migration
   destination MAY create the volume **standby (created, not booted)** under a
   `handoff_prepared` ticket while the source holds `E`; no guest vCPU runs. The
   receiver resumes when the transfer completes, coincident with the source
   pausing, and the destination activates `E+1`. A standby create carries no
   epoch and MUST be revoked if cutover fails.
4. The export record (`<mount>/.chv/leases/<volume_id>.lease`) is a **fence
   witness**, not the arbiter. It is written after the CP commit with temp file
   + `fsync` + `rename` so readers never see a partial record. `O_CREAT|O_EXCL`
   is only first-creation detection. **Atomic rename is not compare-and-swap**
   and NFS locks are never authority.
5. Lease record fields: `volume_id`, `owner_node`, `epoch`, `acquired_at`,
   `expires_at`, `holder_boot_id`, `state ∈ {free, held, handoff_prepared,
   handoff_active, fenced, suspect}`, and `violation_reason`. An absent row is
   equivalent to `free`. `handoff_prepared` is the only state in which a
   non-owner may have the file open, and it is not writable.

   | State | Meaning | New grant | Renew / release / activate |
   |---|---|---|---|
   | `free` (absent row) | No owner. | allowed (new epoch) | n/a |
   | `held` | One node owns write authority at epoch `E`. | refused to another node; the owner's acquire is a renewal | owner only |
   | `handoff_prepared` | Source still owns `E`; destination holds a non-writable `E+1` ticket. | refused | source renews/releases `E`; destination releases its ticket; activation is CP-internal |
   | `handoff_active` | Destination owns `E+1`; source confirmed stopped. | refused | destination only |
   | `fenced` | Holder confirmed stopped or hard-powered-off; no writer. | refused | refused until operator reconciliation |
   | `suspect` | Authority is not trustworthy (operator override, or a reported `write_unfenced`). Data MAY be inconsistent. | refused `NFS_LEASE_SUSPECT` | refused `NFS_LEASE_SUSPECT` until operator reconciliation |

   A `suspect` row keeps its owner, epoch, and expiry and records the durable
   `violation_reason` (`"<kind>: <reason>"`, for example
   `write_unfenced: pause and stop both unconfirmed`). It is evidence, never a
   grant. Reconciliation is admin-only and fail-closed:
   `POST /admin/volumes/:id/lease/force-release` clears only a
   `suspect`/`fenced` row, requires the observed holder + epoch, a second
   confirmation re-typing the holder (and, for `suspect`, echoing its
   recorded `violation_reason`), and a non-empty reason, records
   `operator-force-release: <admin>: <reason>` in `release_reason`, and emits
   an admin audit row. It is an operator attestation, not a liveness proof: a
   partitioned holder may keep writing until its renewal ladder self-pauses. A
   healthy `held`/handoff row is refused (`NFS_FORCE_RELEASE_REFUSED`); there
   is no automatic or bulk reconciliation.
6. `epoch` is allocated by the CP and persisted in the CP store. An agent MUST
   NOT invent, increment, or reuse an epoch. A lease grant carries the epoch
   the agent is authorized to claim. A witness epoch higher than the grant is
   `NFS_LEASE_FENCED` and stops further grants until reconciled.
7. An expired lease MUST NOT be taken over by another host without a CP grant
   for the next epoch. Expiry alone is not authority: the previous holder must
   be confirmed paused/stopped, confirmed hard-powered-off, or explicitly
   overridden (`suspect`).
8. A host MUST NOT boot or run a VM that writes a volume it does not hold the
   current write lease for. Because `stord` is not interposed on a running
   guest's writes, the agent MUST pause the VM after `t_self_pause = 30 s` of
   failed renewal and stop it if pause is unconfirmed within 10 s, reporting
   `write_unfenced` otherwise (D-CL1). The 10 s pause + 10 s stop ladder runs
   in a dedicated supervised enforcement worker; the 5 s renewal tick only
   dispatches it, so a hanging pause cannot starve renewal or the next
   enforcement episode. Reporting `write_unfenced` (or any
   `ReportVolumeLeaseViolation`) durably closes the volume as `suspect`: the
   control plane records `violation_reason` and **refuses all new grants,
   renewals, releases, and handoff activation** for that volume until an
   operator reconciles it (`NFS_LEASE_SUSPECT`). Expiry does not clear a
   `suspect` row and does not transfer authority. The agent MUST NOT permit a
   guest boot without the current epoch; a standby create is the only
   pre-cutover access and is not a lease. The pause/stop MUST leave a durable
   per-VM fence (volume, epoch, action `paused`/`stopped`/`unfenced`) that
   survives an agent restart and is consulted before any automatic start,
   re-create, or create; automatic reconcile MUST NOT start or create a fenced
   VM. An explicit `StartVm`/`RebootVm`/`ResumeVm` is the only way to return a
   fenced VM's guest vCPUs to execution and MUST first verify, against the live
   CP `volume_lease` row for every attached `nfs` volume, that this node holds
   the **current** epoch (owner, exact cached epoch, state `held`, unexpired),
   failing closed on a control-plane error. Both authority modes enforce this
   for start/reboot/resume, and the Core executor itself consults the durable
   fence before the start/reboot/resume hypervisor call. The start/reboot
   authorization is operation-scoped (the verified operation's derived Core
   operation id, persisted before submission), so an enforcement rewrite of
   the fence invalidates it. `PauseVm`/`ResumeVm` are modeled on the Core path
   (additive migration `0014_pause_resume_operations.sql`): the `resume_vm`
   handler performs the same current-epoch check and persists a separate,
   non-clearing, operation-scoped resume authorization under the derived Core
   operation id before submission; the executor admits only that matching
   authorization and clears only it after adapter resume success while
   retaining the fence. A successful explicit start/reboot — or a delete, on
   every delete path — lifts the fence. A successful resume is epoch-gated but
   does **not** lift it.
9. Releasing a lease is idempotent. A missing record on release is success.
10. Destroying a volume requires: no live session, a released or expired
    lease, and a matching `expected_generation`. This is enforced at three
    points, all reading the CP `volume_lease` row (the only authority; a local
    cache cannot see another host's session):
    (a) the BFF accept gate reads the live row inside the tombstone
    transaction and refuses an unexpired `held` claim with `NFS_LEASE_HELD`, and
    refuses `fenced`, `suspect`, or a handoff-in-flight claim regardless of
    expiry (operator reconciliation / finish-or-abort the migration); an
    expired `held` row clears and the reliance is logged;
    (b) the control plane re-reads the same row immediately before the destroy
    dispatch and refuses the same cases as a retryable dispatch failure;
    (c) the agent closes its cached session, releases its own claim, and MUST
    NOT call `destroy_volume` unless that release is confirmed. An unconfirmed
    release is a retryable `NFS_LEASE_*`/`UNAVAILABLE` refusal. The agent's
    close/release covers its own local session; a live session on another host
    is visible to the control plane only through `volume_lease`.
    `expected_generation` is carried from the caller: the BFF requires it,
    compares it to `volume_desired_state.desired_generation` in the same
    `BEGIN IMMEDIATE` transaction as the tombstone (typed
    `NFS_DESTROY_GENERATION_MISMATCH` on a mismatch), and journals it on the
    `DeleteVolume` operation; dispatch refuses an operation without it; the
    agent requires equality with the generation it last observed for the
    volume and fails closed when it has no observation. When the agent has no
    observation (a volume created or attached before generations were
    recorded), dispatch first backfills the journaled caller value over the
    side-effect-free `ObserveVolumeGeneration` RPC; the accept-time comparison
    remains the authoritative guard and the agent check is defense in depth. A
    volume tombstoned for deletion refuses lease acquisition **and renewal**
    (`NFS_VOLUME_DELETING`) in the same transaction as the grant/extension, so
    neither the agent's “no local claim” release nor a late renew by an expired
    holder can race the destroy.

## 5. Error codes and mapping

| Contract code | Condition | `ChvError` | gRPC | Retry |
|---|---|---|---|---|
| `NFS_EXPORT_UNMOUNTED` | Path is not a mountpoint, the export is gone, or a linked node's observed canonical export identity differs from `export_ref` | `BackendUnavailable` | `UNAVAILABLE` | Bounded; class disabled |
| `NFS_EXPORT_IDENTITY_MISMATCH` | `mount_source` or `fsid` differs from the cluster's recorded export, or a linked `export_ref` has an ambiguous canonical `(server, export_path)` identity (linked surface 409) | `Conflict` | `ALREADY_EXISTS` | No |
| `NFS_EXPORT_UNKNOWN` | A linked volume's `export_ref` is not present in the export registry (placement or cleanup resolution) | `InvalidArgument` (BFF/lifecycle 400) | `INVALID_ARGUMENT` | No |
| `NFS_EXPORT_DISABLED` | A linked placement resolve (create, attach, VM-spec start) targets a disabled export; cleanup (detach/delete) still resolves it | `InvalidArgument` (BFF/lifecycle 400) | `INVALID_ARGUMENT` | No |
| `NFS_PATH_MISMATCH` | Legacy/unlinked or migration preflight: the local mount path differs from the CP record after normalization (the linked E07 resolver ignores the registry's informational `mount_path`); reported on the migration surface as `MIGRATION_DEST_PATH_MISMATCH` | `FailedPrecondition` | `FAILED_PRECONDITION` | No |
| `NFS_LEASE_HELD` | Another node holds a live lease with a current epoch | `Conflict` | `ALREADY_EXISTS` | No |
| `NFS_LEASE_STALE` | Lease exists but its epoch is behind the CP grant | `StaleGeneration` | `FAILED_PRECONDITION` | No; re-request grant |
| `NFS_LEASE_FENCED` | A caller presents an epoch older than the current holder, or the claim is fenced | `StaleGeneration` | `FAILED_PRECONDITION` | No |
| `NFS_LEASE_SUSPECT` | The live claim is suspect and needs operator reconciliation | `FailedPrecondition` | `FAILED_PRECONDITION` | No; operator required |
| `NFS_LEASE_INVALID` | Handoff destination equals the source, or the lease request is malformed (empty operation id, unknown purpose) | `InvalidArgument` | `INVALID_ARGUMENT` | No |
| `NFS_VOLUME_DELETING` | A lease acquire or renew targets a volume whose `volume_desired_state.desired_status` is `Deleting` (the tombstone is authoritative in the grant/extension transaction) | `LeaseRefused` (`Conflict` class) | `ALREADY_EXISTS` | No; the destroy owns the volume |
| `NFS_DESTROY_GENERATION_MISMATCH` | The caller-supplied `expected_generation` does not equal the current volume generation (BFF 409) or the agent's last observed generation (`FAILED_PRECONDITION`) | `FailedPrecondition` (agent); BFF typed 409 | `FAILED_PRECONDITION` / 409 | No; refresh and retry with the new generation |
| `NFS_FORCE_RELEASE_CONFIRMATION_REQUIRED` | Admin force-release `confirm` is not exactly `"force-release"` | BFF 400 (admin HTTP route) | n/a | No; resend exact confirmation |
| `NFS_FORCE_RELEASE_HOLDER_CONFIRMATION_REQUIRED` | `confirm_holder_node_id` does not repeat the inspected `holder_node_id` exactly | BFF 400 (admin HTTP route) | n/a | No; re-inspect and re-type the holder |
| `NFS_FORCE_RELEASE_VIOLATION_CONFIRMATION_REQUIRED` | A `suspect` row force-release does not echo the row's durable `violation_reason` | BFF 400 (admin HTTP route) | n/a | No; re-inspect and echo the reason |
| `NFS_FORCE_RELEASE_REFUSED` | Admin force-release targets a healthy `held`/handoff row (only `suspect`/`fenced` rows may be cleared) | BFF 409 (admin HTTP route) | n/a | No; use the ordinary release/detach path |
| `NFS_LEASE_NOT_PREPARED` | CP-internal handoff activation was requested without a live prepared ticket | `FailedPrecondition` | n/a — CP-internal; no agent-facing RPC | No |
| `NFS_LEASE_NOT_DESTINATION` | CP-internal handoff activation was requested by a node that does not hold the ticket | `FailedPrecondition` | n/a — CP-internal; no agent-facing RPC | No |
| `NFS_LEASE_SOURCE_RUNNING` | CP-internal handoff activation was requested without the orchestrator's positive verification that the source stopped | `FailedPrecondition` | n/a — CP-internal; no agent-facing RPC | No; retry only after source-stop verification |
| `NFS_WRONG_IMAGE_TYPE` | qcow2 requested for `migratable=true`, or raw required by policy | `InvalidArgument` | `INVALID_ARGUMENT` | No |
| `NFS_BUFFERED_IO_NOT_MIGRATABLE` | A migratable disk is not opened with `direct=true` (reported on the migration surface as `MIGRATION_DISK_BUFFERED_IO`; an unreadable applied spec is `MIGRATION_DISK_SPEC_UNRESOLVED`) | `InvalidArgument` | `INVALID_ARGUMENT` | No |
| `NFS_CAPACITY_EXHAUSTED` | Fresh `free_bytes` below requested size, or create fails `ENOSPC` | `ResourceExhausted` | `RESOURCE_EXHAUSTED` | No |
| `NFS_UID_MISMATCH` | Probe file ownership/UID/GID differs from the cluster `chv` identity | `AccessDenied` | `PERMISSION_DENIED` | No |
| `NFS_LEASE_UNAVAILABLE` | The witness record cannot be read or written on the export | `BackendUnavailable` | `UNAVAILABLE` | Bounded; blocks start |
| `NFS_LEASE_UNFENCED` | Conceptual/legacy label for the fail-closed outcome when the holder could neither pause nor stop its VMs after renewal failure. It is **not emitted as a wire code**: the implemented path is the agent's `ReportVolumeLeaseViolation(kind="write_unfenced")`, which closes the row as `suspect`; subsequent lease operations refuse `NFS_LEASE_SUSPECT` (all grants/renew/release/activate refused) | n/a on implemented paths (CP never emits; client keeps a defensive `LeaseRefused` classification) | n/a (not emitted) | No; operator reconciliation via admin force-release required |
| `NFS_NOT_A_MOUNTPOINT` | Path exists but is not a mountpoint | `FailedPrecondition` | `FAILED_PRECONDITION` | No |
| `NFS_WRONG_FSTYPE` | `fstype` is not `nfs`/`nfs4` | `FailedPrecondition` | `FAILED_PRECONDITION` | No |
| `NFS_READ_ONLY` | Export is mounted read-only | `FailedPrecondition` | `FAILED_PRECONDITION` | No |
| `NFS_READ_ONLY_UNSUPPORTED` | A `read_only` disk requests the `nfs` class | `InvalidArgument` | `INVALID_ARGUMENT` | No |
| `NFS_EXPORT_UNREACHABLE` | Bounded probe fails (`ESTALE`/`EIO`/timeout) | `BackendUnavailable` | `UNAVAILABLE` | Bounded |
| `NFS_LOW_SPACE` | Free space below the export watermark | `ResourceExhausted` (degraded, not a hard refuse on existing volumes) | `RESOURCE_EXHAUSTED` | After cleanup |

Rules: `NFS_EXPORT_UNMOUNTED` disables the class in inventory until
validation passes again; it never falls back to a local path. Every refusal is
terminal for the operation and is journaled as such. `ENOSPC` observed
mid-write is `NFS_CAPACITY_EXHAUSTED` plus a degraded health observation.
`NFS_READ_ONLY` describes the export mount and is a precondition failure;
`NFS_READ_ONLY_UNSUPPORTED` is the permanently unsupported read-only disk mode
for the `nfs` class (v1 has no shared-reader authority) and is refused at
dispatch and at the agent before any lease is acquired.

Implementation note for the degraded observation (`#983`):

- It is keyed **per volume**, not per export: `GetVolumeHealth(volume_id)` is
  the only health surface, so a per-export key would need new proto surface.
- It is **in-memory only** (no table, no migration) and TTL-bounded (ten
  minutes). It is **lost on a stord restart**: a still-full export reads
  `unknown` until the next refusal, not `degraded`.
- It is recorded only by the `nfs` class, and only for the
  `NFS_CAPACITY_EXHAUSTED` refusal (create/open, and a copy/publish `ENOSPC`
  whose operation resolves to the `nfs` class). The observation's
  `last_error` is the refusal's own reason string, byte-identical to the
  stord `ChvError` reason (no re-formatting).
- It is cleared by a successful `open` of the same volume, by a successful
  live-session `health()` probe, and by `destroy`. A live session's own probe
  always wins; TTL expiry covers a detached volume with no later operation.
- A non-`nfs` class records **no** export observation; its capacity refusals
  keep `CAPACITY_EXHAUSTED`/`CLONE_CAPACITY` unchanged.

The three activation codes (`NFS_LEASE_NOT_PREPARED`,
`NFS_LEASE_NOT_DESTINATION`, `NFS_LEASE_SOURCE_RUNNING`) are control-plane
internal: the store's `activate` primitive emits them, but there is no
agent-facing RPC for activation, so no agent ever receives them over the wire.
They are listed so the E09 orchestrator and its logs share one vocabulary.
`NFS_LEASE_SUSPECT` and `NFS_LEASE_INVALID` are reachable from the
agent-facing acquire/renew/release surface and map as shown. The
`ReportVolumeLeaseViolation` RPC is the non-granting exception to that surface:
it can only close an owned row, and it reports `NFS_LEASE_STALE` for a wrong
node/epoch and `NFS_LEASE_FENCED` when no live row exists.

## 6. Idempotency and retries

1. Open/create replay uses the existing `operation_id` semantics; a replay
   with the same locator returns the same handle.
2. Attach is idempotent per `(volume_id, vm_id)` while the lease epoch is
   unchanged. Re-attaching with a different epoch requires a detach first.
3. Lease acquisition is idempotent for the same `(volume_id, owner_node,
   epoch)`. A second acquisition by the same node returns the existing lease.
4. Detach releases the lease; replaying detach with no session and no lease
   succeeds.
5. A crash between "lease acquired" and "session recorded" is recoverable:
   the lease record is authoritative, and the next attach from the same node
   with the same epoch adopts it rather than creating a second record.
6. A crash after "session recorded" but before "attach ack" is resolved by
   inspecting the lease and the session list; the operation is in-doubt and
   MUST be surfaced as `CONFLICT`, not retried blindly.

## 7. Compatibility and versioning

1. `nfs` is a new class value in the legacy-stord vocabulary. It MUST NOT be
   translated to `local` or `local-file` at any boundary; a class mismatch is
   `InvalidArgument`.
2. An older agent that does not know `nfs` must refuse it, not open it as a
   local file. The CP must therefore place `nfs` volumes only on nodes whose
   inventory advertises the class.
3. `migratable`, `image_type`, `export_ref`, and `lease_epoch` are additive
   columns with safe defaults (`false`, `raw`, null, null). `export_ref` is
   the only E07 portable-export addition; E08 reuses `export_ref` for the
   offline copy/commit flow, and the separate `storage_pool_ref`/relative
   locator model remains absent. For a non-`nfs` class, `image_type`
   is the volume's declared format: the CP emits a top-level `image_type` in
   the create/attach spec only when the row is `qcow2` (a `raw` row emits no
   key, keeping the pre-#984 bytes and the agent's autodetect). The `nfs`
   class instead carries `image_type` inside its validated export block.
4. Downgrading to a build without `nfs` leaves the columns in place and makes
   `nfs` volumes unopenable. That is an honest failure; it MUST NOT be papered
   over by a local open.
5. The class is labelled **interim** in the support matrix until the sunset
   condition is met.
6. A declared `qcow2` volume requires a pre-existing qcow2 file. stord refuses
   a declared-qcow2 open with `INVALID_ARGUMENT` (`field: image_type`) when the
   locator has no file or the existing file's content is not qcow2; it never
   materialises a sparse raw file under a qcow2 declaration. This applies to
   every class; provisioning must place a real qcow2 image at the locator
   first.

### Sunset clause

Per ADR-031: when Volvisor advertises an equivalent shared-filesystem provider
and the transition plan's P7 flips ownership, `nfs` volumes are migrated to the
successor provider and the legacy-stord `nfs` class is retired. Until then the
class is explicitly **interim**, MUST be labelled as such in the support
matrix, and MUST NOT be described as the strategic storage architecture.

## 8. Security

1. The mount is operator-provided. CHV MUST NOT mount, unmount, or reformat an
   export in v1; no new mount privilege is granted to any service user.
2. Export options (`no_root_squash`, `all_squash`, `anonuid`) are the
   operator's responsibility but MUST be recorded and validated for
   consistency. A mismatch that would let one host write as root and another
   not is refused.
3. Lease files MUST NOT contain secrets or guest data. They carry identity and
   epoch only.
4. Two hosts writing the same volume is the primary data-loss risk. The lease
   plus epoch is the control; "the VM looked stopped" is not.
5. NFS traffic is unencrypted unless the operator provides `sec=krb5p` or a
   tunnel. The residual risk MUST be documented; it MUST NOT be described as
   encrypted storage.

## 9. Observability

Required metrics: `chv_nfs_export_health{export_ref,status}`,
`chv_nfs_export_free_bytes{export_ref}`, `chv_nfs_lease_held{export_ref}`,
`chv_nfs_lease_conflicts_total{code}`, `chv_nfs_lease_takeovers_total{result}`,
and `chv_nfs_io_errors_total{export_ref,op}`.

Required logs: mount validation result with every check, lease acquire/release/
takeover with `volume_id`, `owner_node`, `epoch`, and expiry. Required audit:
lease takeover, forced detach, destroy.

Alerts: export unmounted; free space below threshold; lease conflict rate > 0
sustained; lease held by a node that is `Unreachable` beyond expiry.

## 10. Examples

Successful mount validation:

```json
{"mount_path":"/mnt/chv-nfs","mount_source":"nas01.example:/exports/chv",
 "fstype":"nfs4","nfs_version":"4.1","fsid":"0x5f3a1c2b","read_only":false,
 "uid":"chv:998","probe":"ok","result":"ok"}
```

qcow2 refusal for a migratable volume:

```json
{"code":"NFS_WRONG_IMAGE_TYPE","volume_id":"vol-9",
 "message":"migratable=true requires raw; qcow2 image locking prevents a
 two-host open. Create as raw or set migratable=false."}
```

Lease conflict:

```json
{"code":"NFS_LEASE_HELD","volume_id":"vol-9","owner_node":"node-b",
 "epoch":12,"expires_at":"2026-12-08T10:05:00Z"}
```

Stale epoch takeover attempt:

```json
{"code":"NFS_LEASE_STALE","volume_id":"vol-9","granted_epoch":14,
 "recorded_epoch":12,"message":"a CP grant for epoch 14 is required to take
 over an expired lease"}
```

## 11. Open questions

1. NFS v3 fallback: permitted with a recorded caveat, or refused outright?
   The brief recommends v4.1 minimum with v3 documented; the contract should
   decide before E07.
2. Lease durability across an NFS server reboot: the record file survives, but
   locks do not. Is an epoch bump after a server reboot mandatory? Recommended
   yes, via a server boot id in the record.
3. Who probes capacity — every host (N× cost) or a single elected host? v1
   reads `statfs` locally on each host and lets the CP reconcile.
4. Is one export per cluster sufficient, or do we need per-datastore exports
   with separate free-space accounting? v1 assumes one export.
