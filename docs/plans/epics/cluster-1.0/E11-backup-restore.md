---
title: "E11 — Backup and restore v1"
labels:
  - p2
  - pre-production
program: cluster-1.0
wave: 6
depends_on:
  - E04
  - E07
---

## 1. Summary

Replace the 501 backup fence with a real crash-consistent backup engine:
pause-snapshot-resume, raw disk export to NFS (S3 behind the same interface),
encrypted manifests, retention, and a restore path that proves itself by
booting a scratch VM.

## 2. Goal

A scheduled backup produces a verifiable manifest and objects; a restore
creates new volumes and a new VM, never overwrites the source, and is only
"done" when the validation VM boots and passes a health check.

## 3. Scope

- Backup job config, schedule, retention, target, encryption.
- Pause window with a cost preflight and bounded duration.
- Deterministic `backup_id`, manifest written last, checksums.
- Stord snapshot/clone/restore RPCs on the `nfs` class and the snapshot lease
  (owned here, not by E04 or `chv-volume-backend-v1`).
- Restore to new volume ids / new VM id.
- Lifecycle states `Uploaded → Verified → RestoreValidated` and RPO/RTO
  measurement.
- Removal of the route fence only after the criteria pass.

## 4. Non-goals

- Incremental/CDC backups or application-consistent hooks.
- Local-storage VM backup (refused at job creation).
- CP database/PKI backup/replication (ADR-051 / E14; separate from this epic).
- Cross-cluster restore.

## 5. Dependencies

- E04 (local snapshot/clone primitives), E07 (`nfs` class).
- E11 itself adds the shared-storage snapshot/clone/restore RPCs and the
  snapshot lease as stord operations; `chv-volume-backend-v1` does not advertise
  them (D-CL9).

## 6. Design

> restore validation is part of done; never overwrite in place.

Backup is `pause → snapshot → resume` with a hard pause bound. Before pausing,
the job estimates the snapshot cost from volume size and measured export
throughput; if it cannot fit the window it refuses
(`BACKUP_PAUSE_WINDOW_EXCEEDED`) or requires an explicit longer window. NFS has
no reflink, so the fallback full copy is synchronous and pauses the VM for the
copy; `snapshot_mode = reflink | full_copy | server_copy` is recorded. The
manifest is written to the target last, so its existence means the set is
complete. Checksums cover plaintext before encryption; object integrity is
verified after upload.

`backup_id = bk-{vm_id}-{window_start_utc}-{policy_rev}`; `run_id` (ULID) exists
only for one attempt. RPO advances on `Verified`, not on `Uploaded`.
`RestoreValidated` is required by the weekly drill and before #654 is
un-fenced.

Restore always creates new ids. Validation boots a scratch VM on an isolated
network, checks health, and only then destroys the scratch artifacts. NFS
targets require `sec=krb5p` or a signed isolated-L2 exception; S3/HTTP requires
TLS (D-CL7).

### Files and crates

- `crates/chv-webui-bff/src/handlers/backups.rs` (the
  `BACKUP_NOT_IMPLEMENTED` fence and routes, #654)
- `crates/chv-controlplane-service/src/orchestrator.rs` (pause window)
- `crates/chv-agent-core/src/agent_server.rs` (snapshot orchestration)
- `crates/chv-stord-backends/src/local.rs` (raw volume read/snapshot)
- `crates/chv-controlplane-store/src/**` (`backup_jobs`, `backup_history`)
- `cmd/chv-controlplane/migrations/0023_backup_jobs.sql`,
  `0024_backups.sql` (existing)
- `cmd/chvctl/src/**`
- `proposed: cmd/chv-controlplane/migrations/<next-free>_backup_manifests.sql`
- `proposed: crates/chv-backup/` (manifest, checksum, target adapters)

## 7. Work breakdown

1. Manifest schema, deterministic id, checksums, encryption wrapper.
2. Pause/snapshot/resume with a cost preflight and bounded window.
3. NFS snapshot/clone/restore stord RPCs + snapshot lease (`nfs` class only).
4. NFS target adapter; S3 behind the same trait (may ship later).
5. Retention + orphan cleanup.
6. Restore (new ids) and validation job with explicit lifecycle states.
7. RPO/RTO metrics and last-verified-restore age.
8. Remove the 501 fence only after acceptance.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `BACKUP_TARGET_UNREACHABLE` | Target unavailable / auth rejected | `Unavailable` / `AccessDenied` |
| `BACKUP_CHECKSUM_MISMATCH` | Manifest or object digest differs | `Conflict`, 409 |
| `BACKUP_PARTIAL` | Missing objects or no manifest | `Conflict`, 409 |
| `RESTORE_CAPACITY` | Target lacks space | `ResourceExhausted`, 409 |
| `RESTORE_VALIDATION_FAILED` | Scratch VM did not boot or failed health | `Conflict`, 409 |
| `ENCRYPTION_KEY_MISSING` | `key_ref` unresolvable | `AccessDenied`, 403 |
| `RESTORE_IN_PLACE_FORBIDDEN` | Request targets the source VM/volumes | `InvalidArgument`, 400 |
| `BACKUP_PAUSE_WINDOW_EXCEEDED` | Estimated snapshot cost exceeds `max_pause_seconds` and no longer window is authorized | `FailedPrecondition`, 409 |
| `IDEMPOTENCY_CONFLICT` | Same `backup_id` with a different checksum | `Conflict`, 409 |
| `BACKUP_TRANSPORT_UNQUALIFIED` | NFS target is neither `sec=krb5p` nor a signed isolated-L2 exception; or S3 target lacks TLS | `FailedPrecondition`, 409 |

A checksum mismatch quarantines the backup id. `RESTORE_VALIDATION_FAILED`
retains scratch artifacts for inspection.

## 9. Tests and evidence

- Unit: manifest read/write, deterministic id, checksum, retention, pause
  cost preflight, in-place refusal.
- Integration: backup → `Uploaded` → `Verified` → restore → `RestoreValidated`;
  kill the agent mid-upload and prove no manifest; corrupt an object and prove
  quarantine; a no-reflink large volume that cannot fit the pause window is
  refused before pausing.
- Integration: NFS `sec=krb5p`/isolated-L2 exception and S3 TLS are enforced;
  a plaintext tenant-network target is refused.
- 3-node lane: 30-day retention simulation (clock-controlled) and 10 restore
  drills on rotating nodes.
- 5-node lane: concurrent backups of distinct VMs to one export under capacity
  pressure; one restore to a different node.
- Evidence (proposed): `docs/evidence/cluster-1.0/E11-backup-restore.md` with drill
  results, boot times, RPO/RTO, and encryption verification.

## 10. Risks and rollback

- Risk: an unbounded pause stops a guest. Mitigation: hard window, resume on
  timeout, fail the backup.
- Risk: restore overwrites a live VM. Mitigation: in-place is forbidden even
  with `force`; new ids only.
- Risk: a "successful" backup is unverified. Mitigation: no capability claim
  without a passed validation drill.
- Rollback: restore the 501 fence if the engine regresses; keep manifests.

## 11. References

- `docs/specs/adr/036-backup-and-restore-architecture.md`
- `docs/specs/adr/012-*` (snapshot primitives)
- `docs/specs/cluster/backup-restore-spec.md`
- `docs/specs/contracts/chv-backup-restore-v1.md` (§3, §5)
- `docs/specs/contracts/chv-cluster-storage-profile-v1.md` (§3.2)
- `crates/chv-webui-bff/src/handlers/backups.rs` (#654 fence)

**No capability claim.** Until 10 restore drills pass, every backup route keeps
the fence and no doc claims tenant-data protection.
