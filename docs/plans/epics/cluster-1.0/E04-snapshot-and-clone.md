---
title: "E04 — Snapshot and clone in core-managed mode"
labels:
  - p2
  - pre-production
program: cluster-1.0
wave: 3
depends_on:
  - E00
---

## 1. Summary

Make VM and volume snapshot/clone work under the Core authority. Today the
core-managed agent fails these RPCs closed as unsupported; backup (E11) cannot
start until they execute through the Core executor without violating
single-writer ownership.

## 2. Goal

A core-managed VM can be snapshotted and cloned through the existing
`SnapshotVm` / `SnapshotVolume` / `CloneVolume` RPCs, with durable operation
records, restart recovery, and no second writer touching the source volume.

## 3. Scope

- Core executor support for snapshot and clone operations.
- Operation journal + restart recovery for both.
- Local-file backend mechanics for raw and qcow2 clones.
- BFF/CLI/UI surfaces for the operations and their status.
- Explicit refusal where the backend cannot support the operation.

## 4. Non-goals

- Backup scheduling, export, encryption, or restore (E11).
- Cross-host clone, shared-storage snapshot/clone/restore, and snapshot leases.
  Those are E11 stord RPCs on the `nfs` class; `chv-volume-backend-v1` does not
  advertise them and E04 remains local-only (D-CL9).
- Incremental or dirty-tracking snapshots.
- Changing the authority model: Core remains the single writer.

## 5. Dependencies

- E00 (flags). Runs parallel with E03/E05/E06.

## 6. Design

Snapshot and clone are execution operations, not side channels: they are
recorded in `cellhv-core-operations`, they hold the runtime lease for their
duration, and a restart either resumes or terminalises them with a reason.
The current fail-closed arms in `chv-agent-core` are removed only when the
executor path exists for the same RPC.

The source volume stays read-only-locked for the copy window; a clone of a
running VM pauses first (crash-consistent) and resumes after.

### 6.1 Core subject/journal foundation (E04 PR1)

PR1 adds the volume-aware operation subject, journal rows (`volume_id`), and
restart classification. It deliberately enables **no** snapshot or clone
execution: the runtime still returns `Unsupported` and the existing
`agent_server` fail-closed arms stay in place.

Restart policy is fixed in code (`Operation::restart_policy`):

- `accepted` → `Ready` (safe to (re)schedule);
- running volume copy → `InspectRequired` (in doubt, never retried blindly);
- running VM snapshot with the durable paused marker → the classifier returns
  `ResumePausedVmSnapshotThenInspect`, but the durable paused-marker column
  and the resume effector land with the executor PR. Until then the sole
  caller passes `false`, so this arm is unreachable and a running snapshot
  maps to `InspectRequired` (the copy is never re-run blindly);
- running without the durable restart-interruption marker → in flight in the
  live process, not a restart candidate.

Migration `0007` is roll-forward only. Rolling the binary back to a pre-E04
build requires restoring the pre-E04 database backup; the feature stays
disabled until a later E04 PR lands the executor path.

### Files and crates

- `crates/cellhv-core-executor/src/lib.rs`
- `crates/cellhv-core-operations/src/**`
- `crates/cellhv-core-runtime-owner/src/**` (lease during operation)
- `crates/chv-agent-core/src/agent_server.rs` (`snapshot_volume`,
  `clone_volume`, `snapshot_vm` fail-closed arms)
- `crates/chv-stord-backends/src/local.rs` (`LocalFileBackend` copy/rewrite)
- `proto/node/chv-stord-api.proto` (snapshot/clone payloads)
- `crates/chv-webui-bff/src/handlers/snapshots.rs`,
  `crates/chv-webui-bff/src/handlers/vms.rs`
- `cmd/chvctl/src/**`
- `proposed: cmd/chv-controlplane/migrations/<next-free>_snapshot_clone_ops.sql`

## 7. Work breakdown

1. Operation kinds + journal rows + restart semantics in the executor.
2. Volume snapshot (raw/qcow2) and clone through the local-file backend.
3. VM snapshot orchestration (pause → volume snapshots → resume).
4. Remove fail-closed arms behind a capability check; keep the refusal for
   unsupported backends.
5. BFF/CLI/UI status projection and task events.
6. Tests and evidence.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `SNAPSHOT_IN_USE` | Source volume attached to a running VM without pause | `Conflict`, 409 |
| `SNAPSHOT_UNSUPPORTED_BACKEND` | Backend cannot snapshot (e.g. remote class) | `Unimplemented`, 501 |
| `CLONE_CAPACITY` | Destination lacks space for the copy | `ResourceExhausted`, 429 |
| `OPERATION_IN_DOUBT` | Restart found a non-terminal op with unknown side effects | `Conflict`, 409 |
| `STALE_GENERATION` | Operation references a superseded volume generation | `FailedPrecondition`, 409 |

`OPERATION_IN_DOUBT` MUST NOT be retried blindly; it is surfaced for
inspection. Removing the fail-closed arms without a working path would be a
regression and is explicitly rejected in review.

## 9. Tests and evidence

- Unit: journal transitions, restart recovery, pause/resume ordering,
  backend capability checks.
- Integration: snapshot a stopped VM, snapshot a running VM (pause window),
  clone, restart the agent mid-copy, assert `OPERATION_IN_DOUBT` or recovery.
- 3-node lane: snapshot on each node and confirm no cross-node volume access.
- 5-node lane: concurrent snapshot/clone on separate nodes; no shared writer.
- Evidence (proposed): `docs/evidence/cluster-1.0/E04-snapshot-clone.md`.

## 10. Risks and rollback

- Risk: a resumed VM writes while the copy reads → torn snapshot. Mitigation:
  pause or freeze before copy; never rely on timing.
- Risk: removing fail-closed arms exposes an unimplemented path. Mitigation:
  the capability check stays until the executor test passes in CI.
- Rollback: restore the fail-closed arms behind the flag; no data migration.

## 11. References

- `docs/specs/adr/012-*` (snapshot primitives)
- `docs/specs/adr/029-multi-host-dispatch.md` (authority mode)
- `docs/specs/contracts/chv-backup-restore-v1.md` (§3.4 prerequisites)
- `docs/specs/cluster/backup-restore-spec.md`
- `docs/specs/component/live-migration-spec.md` (pause semantics)

**No capability claim.** A passing snapshot test is not a backup: do not
remove the 501 backup fence (E11) on this evidence. E04 does not make NFS
snapshots available; E11 owns the shared-storage snapshot/clone/restore RPCs and
the snapshot lease.
