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
- `docs/specs/cluster/nfs-shared-storage-spec.md` (§5.7, the normative procedure)
- `docs/specs/component/live-migration-spec.md` (#394 boundary)

## 12. Design decisions (2026-12-11)

These refine §6 and supersede its "proposed" file sketch where they differ.
The normative procedure is
[`nfs-shared-storage-spec.md` §5.7](../../specs/cluster/nfs-shared-storage-spec.md).

| ID | Decision | Why |
|---|---|---|
| D-E08-1 | The byte loop runs **in stord**; the agent is a carrier (`CopyVolume` → stord), the CP orchestrates and journals. | `LocalFileBackend` serves `local` and `nfs` in one process, so source and destination are co-resident and the copy is file-to-file. The CP has no datapath and must not mount the export (ADR-004, ADR-031); the agent only relays session RPCs. |
| D-E08-2 | The entry gate is **detached**, not "VM stopped". | `stop_vm` does not release the write lease; only detach does. A stopped-but-attached volume is exactly `VOLUME_MIGRATION_SOURCE_BUSY`. |
| D-E08-3 | The `volume_id` is kept; commit swaps `storage_class`/`image_type`/`migratable`/locator in one CP transaction after verification. Commit is **automatic** once the digests match; post-commit rollback is a reverse locator swap while detached. | Specs, snapshots, and lease rows key on `volume_id`. Automatic commit avoids a new indefinite `Verified` state whose temp the reaper must never reclaim. This narrows §1's "until the operator commits" to "the operation commits"; recorded as a wording deviation, not a safety one, because the source locator and bytes are retained. |
| D-E08-4 | SHA-256 over the **full logical range**, computed by stord on both sides and compared by the CP; node-attested. `fsync` of file and parent directory precedes the destination digest and follows the rename. | Holes are materialised by the backend, so an "allocated extents" digest would be copy-dependent; the existing `compute_volume_digest` is the only implementation permitted. The backend's `write_block` does **not** fsync today, so a new sync primitive is part of the work — without it `fsync=true` would be a lie. |
| D-E08-5 | Capacity is budgeted on `capacity_bytes` fully allocated, never `st_blocks`. | Sparse sources materialise; budgeting allocated bytes would pass preflight and ENOSPC mid-copy. |
| D-E08-6 | A non-terminal `MigrateVolume` blocks attach/start of that volume, and stord refuses a second `OpenVolume` while the copy session is live; the copy session closes only after the CP commit. | Closes the window between `rename` and the locator switch, where a racing attach would write the old class and split the volume. |
| D-E08-7 | A dedicated `VolumeCopyReaper` reclaims stale rows and terminal/missing operations' temps through stord's `DestroyVolumeCopy(copy_id, temp locator)`; the temp's absolute path is reported on `VolumeCopyStatus.temp_locator` and journaled. | `MigrationReaper` is VM-shaped (phases, source resume, agent cancel); overloading it would entangle two state machines. Destroy is idempotent and session-gated. |
| D-E08-8 | Every deterministic refusal (`VOLUME_MIGRATION_UNSUPPORTED`, `VOLUME_MIGRATION_IN_PROGRESS`, `VOLUME_MIGRATION_NOT_READY`, `NFS_CAPACITY_EXHAUSTED`) is `ChvError::Precondition { code, reason }`, which maps to `FAILED_PRECONDITION`/409 and is never retried. stord's `Result.error_code` carries the **contract** code (the transport class stays in `status`), so the agent never string-matches `human_summary`. | `ChvError::Conflict` has no code field and would surface a bare `CONFLICT`. Same mapping E09 uses for its preflight refusals. |
| D-E08-9 | The rename is a separate stord RPC (`CommitVolumeCopy`), called by the CP only after it has compared the digests; stord validates that the final path is `{mount}/{volume_id}.img` in the temp's directory, refuses an existing unrelated file instead of overwriting it, fsyncs the directory, and replays the recorded absolute path. The copy session stays live through the rename. | The CP cannot rename on the export: it has no datapath and must not mount it (ADR-004). Renaming inside `CopyVolume` would remove the CP's digest comparison from the commit decision. Overwriting is refused because `rename(2)` would otherwise silently destroy whatever occupied the final name. |
| D-E08-10 | Paths are node-local. The CP→agent request carries volume id, operation id, target class, the target **export identity** (mount path + fsid — the same fields `OpenVolume` validates), and the lease grant, but never a volume, temp, or final locator. The agent derives the temp (`{mount}/{volume_id}.migr-{op8}.img`) and final (`{mount}/{volume_id}.img`) locators, and stord re-proves the export fence before any write. The agent reports the absolute temp locator plus both digests to the CP. | The CP stores no volume locator today (the agent derives `{runtime_dir}/{volume_id}.img` from the spec), has no mount, and must not gain one (ADR-004). A CP-composed volume/temp path would be a second, unverified source of truth; the export identity is already a CP-owned storage-profile field and is fenced (`fstype` + `fsid`) before use. |
| D-E08-11 | The copy/commit datapath re-runs the NFS export fence (`fstype` + `fsid`) before creating the temp, before hashing the destination, and immediately before the rename; the lease witness is written only after the same fence. | CP preflight runs on another host at another time, so it cannot prove the mount is still the expected export. Unmounted exports leave the mountpoint directory on local storage, and an unfenced copy would write and verify a complete volume on the wrong filesystem. |
| D-E08-12 | Commit's no-replace is atomic (`renameat2(RENAME_NOREPLACE)`, `link(2)` fallback), not `metadata`-then-`rename`; `renamed_path` is recorded before the directory fsync so a post-rename fsync failure is retried to completion instead of refusing our own output. Replay is resolved **before** the session/authority gates; copy sources open with `create_if_missing=false`; admission distinguishes `Created` from `Existing` so only the creator opens the source and cleans up. | A check-then-act rename lets a second commit silently replace the first volume. Re-creating a vanished source as sparse zeros would copy and "verify" an empty volume. A loser in a same-`copy_id` race removing the winner's registry entry would make a live copy unreachable. |

**No capability claim.** Offline copy is not live storage migration; do not
advertise zero-downtime volume moves.
