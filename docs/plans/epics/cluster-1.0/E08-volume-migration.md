---
title: "E08 — Offline volume migration local to NFS"
labels:
  - p2
  - pre-production
program: cluster-1.0
wave: 4
depends_on:
  - E07
---

## 1. Summary

Provide the offline copy path that moves a VM's volumes from a local class to
the `nfs` class, with checksum verification, a documented downtime window, and
a rollback that leaves the source intact until the operator commits.

## 2. Goal

A stopped VM's volumes can be copied to the shared export, verified, and
re-attached with a new locator, or the operation can be rolled back without
data loss.

## 3. Scope

- Copy tool/command for raw volumes local → `nfs`.
- Checksum of source and destination; refuse on mismatch.
- Downtime window and operator-facing preconditions.
- Rollback before commit; source never deleted automatically.
- Lease acquisition on the destination before the VM starts there.

## 4. Non-goals

- Online or live volume migration (not claimed; #394 stays out of scope).
- qcow2 → raw conversion beyond what the destination class requires.
- Copying a running VM's disk without a stop.
- Backup/restore (E11) or cross-cluster copy.

## 5. Dependencies

- E07 (nfs class, lease, mount).

## 6. Design

The copy is a plain read/write with `fsync` at completion, followed by a
checksum compare. The source is opened read-only for the duration. The
destination volume is created under a temporary id and renamed/committed only
after verification; a crash leaves an orphan temp volume that the reaper
removes.

The VM must be stopped. If it is running, the tool refuses with
`VOLUME_MIGRATION_SOURCE_BUSY` rather than pausing silently.

### Files and crates

- `proposed: crates/chv-volume-migrate/` (copy + verify library and binary)
- `crates/chv-stord-backends/src/local.rs` (read/open primitives)
- `crates/chv-stord-core/src/**` (destination create/commit/destroy)
- `cmd/chvctl/src/**` (`volume migrate` command)
- `crates/chv-webui-bff/src/handlers/vms.rs` (status projection)
- `proposed: cmd/chv-controlplane/migrations/<next-free>_volume_migration_ops.sql`

## 7. Work breakdown

1. Preconditions: VM stopped, source readable, destination class advertised.
2. Copy with bounded buffers and progress reporting.
3. Checksum + size verification.
4. Commit (verified finalize + durable operation record) and rollback paths.
5. Orphan temp cleanup in the reaper.
6. CLI + BFF progress/status.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `VOLUME_MIGRATION_SOURCE_BUSY` | VM running or volume attached | `Conflict`, 409 |
| `VOLUME_MIGRATION_CHECKSUM_MISMATCH` | Source/destination digest differs | `Conflict`, 409 |
| `VOLUME_MIGRATION_ROLLBACK_INCOMPLETE` | Commit failed and cleanup could not finish | `Conflict`, 409 |
| `NFS_CAPACITY_EXHAUSTED` | Destination export lacks space | `ResourceExhausted`, 409 |
| `VOLUME_MIGRATION_UNSUPPORTED` | Source or destination class not permitted | `Unimplemented`, 501 |

A checksum mismatch quarantines the destination temp volume; it is never
committed. `ROLLBACK_INCOMPLETE` is surfaced for an operator, not retried.

## 9. Tests and evidence

- Unit: checksum mismatch, preconditions, commit/rollback state machine,
  orphan cleanup.
- Integration: copy a raw volume, verify, re-attach on the destination; kill
  the process mid-copy and assert no committed volume.
- 3-node lane: move a VM from local on node-a to nfs, start it on node-b.
- 5-node lane: two concurrent copies to one export under capacity pressure;
  one succeeds, one refuses.
- Evidence (proposed): `docs/evidence/cluster-1.0/E08-volume-migration.md` with timing,
  checksums, and rollback transcript.

## 10. Risks and rollback

- Risk: operator believes the copy is online. Mitigation: the tool requires a
  stopped VM and prints the downtime window; docs say "offline".
- Risk: partial commit leaves an unstartable VM. Mitigation: temp id + commit
  only after verification; source retained.
- Rollback: detach destination, re-attach source locator, delete temp volume.

## 11. References

- `docs/specs/adr/031-shared-storage-migration-substrate.md`
- `docs/specs/adr/004-storage-datapath.md`
- `docs/specs/contracts/chv-cluster-storage-profile-v1.md` (§3.2, §6)
- `docs/specs/cluster/nfs-shared-storage-spec.md`
- `docs/specs/component/live-migration-spec.md` (#394 boundary)

**No capability claim.** Offline copy is not live storage migration; do not
advertise zero-downtime volume moves.
