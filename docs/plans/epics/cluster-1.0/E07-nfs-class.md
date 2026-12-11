---
title: "E07 — NFS storage class with single-writer lease"
labels:
  - p1
  - pre-production
program: cluster-1.0
wave: 4
depends_on:
  - E00
---

## 1. Summary

Add the interim `nfs` storage class under the existing `legacy-stord` owner:
mount validation, export identity, raw-volume lifecycle, capacity/health
reporting, the single-writer lease with CP-issued epochs, and the migration
preflight checks that depend on it.

## 2. Goal

Two hosts mount the same export at the same path, open the same volume only
under a valid lease, and refuse a qcow2 volume for a migratable VM before any
I/O happens.

## 3. Scope

- `nfs` class, mount profile, export identity `(mount_source, fsid)`.
- Volume rules: `migratable`, `image_type`, `export_ref`, `lease_epoch`.
- Lease record on the export, atomic create/rename, CP-issued epochs.
- Capacity and export health reporting in inventory and `GetVolumeHealth`.
- Refusal semantics for unmounted/mismatched/misconfigured exports.
- Sunset condition recorded in the contract and support matrix.

## 4. Non-goals

- A new storage owner; owner stays `legacy-stord | volvisor`.
- Mount lifecycle automation (v1 mounts are operator-provided).
- Online local→NFS conversion (E08).
- Backup export/restore (E11), Ceph/iSCSI, or Volvisor shared filesystems.

## 5. Dependencies

- E00. Can start after E00, in parallel with Wave 1–3.

## 6. Design

> raw only for migratable; qcow2 refused; single-writer lease.

The class reuses `LocalFileBackend` mechanics on an NFS mount; it does not
fork them. Cloud Hypervisor sets `image_type` but never `_disable_image_lock`,
so a qcow2 file cannot be opened by two hosts — a migratable volume is raw by
construction, and the create path refuses qcow2.

Exclusion between hosts is the CP-committed `volume_lease` row, not NFS locks,
not atomic rename, and not "the VM looked stopped". The export record is a
fence witness; the CP allocates the epoch and an agent may never invent one.
The lease governs **write authority and guest-execution permission**, not open
exclusivity: under a CP-issued `handoff_prepared` ticket a migration destination
may take a standby no-write open while the source holds `E`, and may activate
`E+1` only after cutover.

Migratable disks MUST also be opened with Cloud Hypervisor `direct=true`
(O_DIRECT). Buffered I/O gives two hosts incoherent page caches; there is no
NFS mount option that fixes it. The mount itself MUST be `hard` with bounded
`timeo`/`retrans`; `soft` is forbidden for volume exports.

### Files and crates

- `crates/chv-stord-backends/src/local.rs` (`LocalFileBackend`, class
  `local-file` mechanics reused for `nfs`)
- `crates/chv-stord-core/src/**` (open/attach/destroy, health)
- `crates/chv-agent-core/src/resources.rs` (inventory storage classes)
- `proto/node/chv-stord-api.proto` (`BackendLocator`, `OpenVolumeRequest`,
  `GetVolumeHealth`; additive lease RPCs)
- `crates/chv-controlplane-service/src/orchestrator.rs` (placement by class)
- `crates/chv-webui-bff/src/handlers/nodes.rs` (volume detail)
- `proposed: cmd/chv-controlplane/migrations/<next-free>_nfs_volume_fields.sql`

E07.1c inventory notes:

- **One backend implementation, two class names.** `nfs` is not a second
  stord backend; its locators are served by the same `LocalFileBackend`.
  The agent therefore reports `["local", "nfs"]` when the mount qualifies:
  `local` is the node's backend class and `nfs` is the extra class name that
  one backend implementation serves. A node whose stord backend is
  `lvm`/`ceph`/`iscsi` has no file backend and never advertises `nfs`.
- **`require_sparse = false` is a reporting waiver, not a qualification
  waiver.** It only downgrades a sparse-hole probe failure from an error
  status to `status = Ok` with `sparse_capable = false`, so the control plane
  can show the reason. Advertisement and placement eligibility still require
  `sparse_capable == true` (ADR-031 §1.1).
- **E07.1c's advertisement is inert for volume operations until E07.2**
  extends `LocalFileBackend`'s accepted classes to `nfs`. The two changes
  must ship in the same branch/PR: advertising the class before the backend
  accepts `nfs` locators would create placement targets that cannot open a
  volume.

## 7. Work breakdown

1. Mount validation + export identity probe + inventory advertisement.
2. Volume fields and create/open refusal for qcow2-on-migratable.
3. Lease record format, atomic create/rename, expiry.
4. CP epoch allocation and lease grant RPCs.
5. Capacity/health reporting and freshness degradation.
6. Attach/detach lease enforcement and destroy guards.
7. Support-matrix row labelled interim.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `NFS_EXPORT_UNMOUNTED` | Path not a mountpoint or export gone | `Unavailable`, 503 |
| `NFS_FACTS_STALE` | No mount report, report older than the inventory bound, future-skewed, or the class is no longer advertised | `Unavailable`, 503 |
| `NFS_EXPORT_IDENTITY_MISMATCH` | `mount_source`/`fsid` differs across hosts | `Conflict`, 409 |
| `NFS_LEASE_HELD` | Another node holds a live lease | `Conflict`, 409 |
| `NFS_LEASE_STALE` | Recorded epoch behind the CP grant | `StaleGeneration`, 409 |
| `NFS_WRONG_IMAGE_TYPE` | qcow2 requested for `migratable=true` | `InvalidArgument`, 400 |
| `NFS_BUFFERED_IO_NOT_MIGRATABLE` | Migratable disk not opened with `direct=true` | `InvalidArgument`, 400 |
| `NFS_LEASE_FENCED` | Caller presents a stale epoch | `StaleGeneration`, 409 |
| `NFS_CAPACITY_EXHAUSTED` | Fresh free space below request, or `ENOSPC` | `ResourceExhausted`, 409 |
| `NFS_UID_MISMATCH` | Probe file ownership differs from the cluster identity | `AccessDenied`, 403 |

`NFS_EXPORT_UNMOUNTED` disables the class in inventory until validation
passes again; it never falls back to a local path.

## 9. Tests and evidence

- Unit: image-type matrix, lease state machine, epoch comparison, export
  identity comparison, freshness degradation.
- Integration: two agents against one export — second write attach refused;
  lease expiry alone does not transfer authority; CP grant then takeover
  succeeds. Standby open is accepted only under a CP `handoff_prepared`
  ticket, is not a write lease, and is revoked on failed cutover. Atomic rename
  is not treated as CAS; an active-I/O expiry test proves the agent pauses and
  then stops the VM, and reports `write_unfenced` when neither succeeds.
- Integration: `direct=true` is persisted on migratable disks; a buffered
  config is refused with `NFS_BUFFERED_IO_NOT_MIGRATABLE`.
- 3-node lane: mount on three hosts, same path/export, create raw, attach,
  detach, destroy.
- 5-node lane: simultaneous attach race (exactly one winner); NFS server
  disconnect during I/O → degraded health + typed error.
- Evidence (proposed): `docs/evidence/cluster-1.0/E07-nfs-class.md` with mount probes,
  lease transcripts, and the refusal matrix.

## 10. Risks and rollback

- Risk: two writers on one volume → data loss. Mitigation: lease + epoch; the
  agent refuses I/O after expiry; tested race.
- Risk: silent path/export divergence. Mitigation: identity check at startup
  and before preflight; refusal over warning.
- Rollback: disable `storage.nfs.enabled`; existing volumes remain readable
  only where the class is re-enabled, never opened as local files.

## 11. References

- `docs/specs/adr/031-shared-storage-migration-substrate.md`
- `docs/specs/adr/004-storage-datapath.md` (amended for the interim class)
- `docs/specs/adr/028-volvisor-storage-orchestration.md` (sunset owner)
- `docs/specs/cluster/nfs-shared-storage-spec.md`
- `docs/specs/contracts/chv-cluster-storage-profile-v1.md` (§3–§5, sunset)
- `crates/chv-agent-runtime-ch/src/process.rs` (image lock behaviour)

**No capability claim.** `nfs` is interim and single-export; do not describe it
as the strategic storage architecture or claim multi-export support.
