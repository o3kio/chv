# Backup and Restore Spec (cluster v1)

**Status:** Proposed — 2026-12-08
**Owner:** `chv-controlplane-service` (backup/restore jobs — Proposed module), `chv-stord-backends` (raw snapshot), `chv-agent` (pause/resume, restore boot)
**Authority:** [ADR-012](../adr/012-disk-migration-precopy.md) (volume copy primitives; not a backup claim), [ADR-004](../adr/004-storage-datapath.md) (host-side storage), [ADR-028](../adr/028-volvisor-storage-orchestration.md) (snapshot for Volvisor-owned volumes is refused — out of scope); new ADR-036 `docs/specs/adr/036-backup-and-restore-architecture.md` (Proposed)

**Program:** [`docs/plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §D7 (Wave 6).
**Contract:** proposed [`chv-backup-restore-v1`](../contracts/chv-backup-restore-v1.md).
**Baseline that must change:** today every backup route answers
`501 NOT_IMPLEMENTED` and the WebUI has no backup surface
(`docs/DEPLOYMENT-ARCHITECTURE.md` §5 UC-9, §7 "Backup/restore"). This spec
defines the engine that replaces that fence.

## 1. Purpose

Provide crash-consistent VM backup and tested restore for cluster workloads:
pause the VM briefly, snapshot its raw disks on the shared export, resume,
export the snapshot plus a metadata/checksum manifest to a backup target, and
restore into **new** volumes/VMs. A backup is not "done" until a restore
validation boots the copy and passes a health check.

## 2. Scope

- Pause → snapshot → resume for crash consistency (v1).
- Raw disk snapshot on the `nfs` class via reflink (`FICLONE`) or full copy.
- Metadata + checksum manifest per backup.
- Export to NFS or S3 (S3 behind the same interface; NFS first).
- Retention, encryption in transit and at rest, key management.
- Restore as new volume/VM, never in-place overwrite.
- Restore validation job: boot, health check, report.
- RPO/RTO definitions and measurement.
- Failure modes and capacity planning.

## 3. Non-goals

- Changed-block tracking (CBT) or incremental backups. v1 is full only.
- Application-consistent quiescing (guest fs-freeze, VSS, DB hooks). v1 is
  crash-consistent; the docs must say so.
- Immutable / WORM / air-gapped backup targets. Not in v1.
- Backup of local (`local`, `lvm`) volumes. Local disks are not backed up in
  v1; a VM with any local disk is not backup-eligible (typed refusal).
- Snapshot/restore for Volvisor-owned volumes (refused; contract §10).
- Restoring in place over a running VM, or reverting a VM to an earlier
  snapshot as part of "restore" (that is a separate snapshot feature).
- Cross-cluster restore. Restore is within the same CP/DB and storage
  namespace.
- Backup/replication of the control-plane database (owned by ADR-051 and
  [`control-plane-replication-spec.md`](control-plane-replication-spec.md); the
  two are separate artifacts and may share a target).

## 4. Terminology

| Term | Meaning |
|---|---|
| Backup run | One execution for one VM producing one restorable set. |
| Snapshot | A point-in-time copy of a raw volume file on the export. |
| Reflink | Filesystem copy-on-write clone (`FICLONE`), O(1), no data copy. |
| Manifest | JSON describing the VM config, disks, sizes, checksums, and app version. |
| Artifact | A manifest plus one or more disk images (and the seed ISO). |
| Export target | NFS export or S3 bucket receiving artifacts. |
| Restore run | Materializing an artifact into new volumes and a new VM. |
| Validation | Booting the restored VM and running a health check. |
| RPO | Maximum acceptable data loss, = backup schedule interval (plus failure lag). |
| RTO | Time from restore request to a validated running VM. |

## 5. Architecture

### 5.1 Backup path

```text
 CP backup job (per VM, per policy)
   │
   ├─ 1. preflight: VM Running/Stopped, all disks nfs+raw, target reachable,
   │       transport qualified, capacity, no migration/backup already running,
   │       estimated snapshot cost fits `pause_max_ms`
   ├─ 2. pause VM (agent → CH API); record pause timestamp
   ├─ 3. for each disk: stord snapshot RPC (E11)
   │        reflink FICLONE(source, snap) if supported
   │        else full copy (stop-the-world, disclosed)
   ├─ 4. resume VM; record resume timestamp
   ├─ 5. compute/record checksums over the snapshot (async, VM running)
   ├─ 6. write manifest (VM config, disk list, sizes, sha256, chv version,
   │       ch snapshot id, seed ISO, network metadata)
   ├─ 7. export manifest + snapshots to target (streaming, resumable)
   ├─ 8. verify target objects (size + checksum, `fsck -n`) → `Verified`
   └─ 9. apply retention
```

The VM is paused only for steps 2–4. With reflink this is the metadata
operation (target ≤ 5 s). Without reflink, the copy happens while paused unless
the policy explicitly allows a background copy after a reflink-like snapshot
(not available in v1), so the pause duration equals the copy duration and the
policy MUST set `allow_stop_the_world_snapshot = true` and disclose the downtime.

### 5.2 Why reflink first

`LocalFileBackend::copy_volume` already copies a file with `tokio::fs::copy`
(`crates/chv-stord-backends/src/local.rs:230-236`) and `prepare_snapshot`
(`local.rs:690`) produces a snapshot file. A full copy of a 100 GiB disk while
the VM is paused is a minutes-long outage. `FICLONE` on the NFS export (or the
underlying filesystem) gives a near-instant snapshot; the exported copy is then
made from the snapshot while the VM runs. If the export does not support reflink,
the job either refuses with `BACKUP_PAUSE_WINDOW_EXCEEDED` (the full copy would
not fit) or falls back to the disclosed stop-the-world copy, per policy.

### 5.3 Snapshot naming and isolation

`<export>/.chv/snapshots/<volume_id>/<snapshot_id>.raw`, where `snapshot_id` is
CP-minted and unique per run. Snapshots are read-only from CHV's perspective
after creation; the backup job never writes to them. The snapshot holds an NFS
lease with a `backup` holder so no VM attach can take it.

### 5.4 Export targets

| Target | v1 | Notes |
|---|---|---|
| NFS | yes (primary) | Same mount validation as [NFS spec](nfs-shared-storage-spec.md) §5.3; a dedicated export, not the VM data export. |
| S3 | yes (behind the same interface; NFS ships first) | Multipart upload, server-side encryption required, TLS required. |
| Local directory | no | Not a backup target; a single disk is not a backup. |

Artifacts are content-addressed by `backup_id`; the manifest is written last so
a partial upload is detectable (no manifest = not restorable).

## 6. State machines

### 6.1 Backup run

```text
 Pending ─► Preflight ─► Pausing ─► Snapshotting ─► Resuming
                │            │            │             │
                │ refuse     │ fail       │ fail        │ fail (VM stays paused? no:
                ▼            ▼            ▼             ▼  resume is retried)
             Refused      Failed       Failed        Degraded
                                                        │
                             (checksums) ─► Manifesting ─► Exporting ─► Verifying ─► Complete
                                                  │            │           │
                                                  ▼            ▼           ▼
                                               Failed       Failed      Failed
```

Rules:

- A failure after `Pausing` MUST attempt resume before any other cleanup. If
  resume fails, the run is `Failed` **and** raises a critical alert; the VM is
  the priority, not the backup.
- `Failed`/`Refused` runs are retried only by policy on the next schedule, never
  mid-run.
- `Complete` requires the artifact to reach `Verified` (manifest + checksums +
  `fsck -n`). `Uploaded` alone does not advance RPO and is not reported as a
  usable restore point.
- Artifact lifecycle is `Uploaded → Verified → RestoreValidated` (D-CL6); a
  failed verification is `FailedValidation` and never advances RPO.

### 6.2 Restore run

```text
 Requested ─► Validating ─► Provisioning ─► Copying ─► Booting ─► HealthCheck
                  │             │             │           │           │
                  ▼             ▼             ▼           ▼           ▼
               Refused       Failed        Failed      Failed     Unhealthy
                                                                      │
                                                          Healthy ─► Complete
```

`Unhealthy` keeps the restored VM for inspection (never auto-deletes); the
operator decides. `Failed` before boot cleans up the new volumes (they are new,
so deletion is safe) and releases capacity.

### 6.3 Restore drill

Same as a restore, but the restored VM is a throwaway: boot, health check,
record `RestoreValidated` or the failure, then stop and delete (after evidence
capture). The drill runs weekly per VM, after a policy/config change, and before
#654 is un-fenced. A failed drill leaves the artifact `Verified` (or
`FailedValidation` if integrity itself failed) and alerts; it never deletes the
artifact, because the operator may want it for diagnosis.

## 7. API and proto surface

Proposed (numbering in `chv-backup-restore-v1`):

| RPC | Purpose |
|---|---|
| `CreateBackupPolicy` / `UpdateBackupPolicy` / `DeleteBackupPolicy` | schedule, target, retention, encryption, VM selector |
| `RunBackup(vm_id, policy_id?, kind=full)` | ad-hoc run; idempotent per `run_id` |
| `ListBackupRuns(vm_id?, state?)` / `GetBackupRun(run_id)` | status, manifest summary, failure reason |
| `DeleteBackup(backup_id, erasure_policy)` | explicit deletion; audited |
| `RestoreBackup(backup_id, target_node_id, new_vm_name, power_on)` | creates new volumes + VM |
| `GetRestoreRun(run_id)` | progress, validation result |
| `ValidateBackup(backup_id)` | run the validation job |
| `GetBackupTargetHealth(target_id)` | reachability/capacity |

Fields: `pause_max_ms`, `allow_stop_the_world_snapshot`, `retain_daily/weekly/
monthly`, `encryption` (`none` refused for S3; `sse-s3`/`age` for NFS),
`target_id`, `include_seed_iso`, `exclude_volumes[]` (must not exclude a boot
disk), `restore_node_id` (required when >1 schedulable node,
[control-plane spec](cluster-control-plane-spec.md) §5.3).

`chvctl backup run|status|list|restore|validate|policy`. The BFF exposes the
same; the WebUI gets backup navigation (removed today because the surface was
`501`).

Typed errors (Proposed, all in
[`chv-backup-restore-v1`](../contracts/chv-backup-restore-v1.md) §5):
`BACKUP_VM_NOT_ELIGIBLE` (local disk/qcow2/Volvisor),
`BACKUP_TARGET_UNREACHABLE`, `BACKUP_CAPACITY_EXHAUSTED`,
`BACKUP_PAUSE_WINDOW_EXCEEDED`, `BACKUP_CHECKSUM_MISMATCH`, `BACKUP_PARTIAL`,
`RESTORE_CAPACITY`, `RESTORE_NODE_REQUIRED`.

## 8. Data model

- `backup_policies(policy_id, name, schedule_cron, target_id, retention_json,
  pause_max_ms, allow_stop_the_world_snapshot, encryption, enabled)`.
- `backup_targets(target_id, kind (nfs|s3), endpoint, options_json,
  credential_ref, encryption, health_state, last_checked_at)`.
- `backup_runs(run_id, vm_id, policy_id, state, started_at, paused_at,
  resumed_at, pause_ms, snapshot_ids_json, manifest_uri, bytes_total,
  checksum_verified, error_code, error_message)`.
- `backup_artifacts(backup_id, run_id, vm_id, manifest_uri, disks_json,
  seed_iso_uri, created_at, expires_at, state)`.
- `restore_runs(restore_id, backup_id, target_node_id, new_vm_id, state,
  created_at, completed_at, validation_result_json)`.
- `backup_validations(validation_id, backup_id, restore_id, booted, health,
  detail_json, created_at)`.

Manifest (JSON, versioned `v: 1`): VM id/name, CPU/memory config, firmware/
kernel, disk list (`volume_id`, size, format=raw, sha256, snapshot uri), seed
ISO, NIC metadata (network id, MAC; **no IP configuration** unless static),
CHV + Cloud Hypervisor versions, source node, `created_at`, `pause_ms`.

Checksums are SHA-256 over the raw bytes, computed from the snapshot (not the
live file), so a concurrent write cannot invalidate them. `qemu-img` is not
required for raw; the digest is computed directly.

## 9. Failure modes and recovery

### 9.1 Snapshot failure

The full copy would not fit, or the target is full: `BACKUP_PAUSE_WINDOW_EXCEEDED`
/ `BACKUP_CAPACITY_EXHAUSTED`. If the VM was paused, resume immediately and mark
`Failed`. Policy decides whether to retry with a stop-the-world copy on the next
schedule (never silently in the same run).

### 9.2 Export failure

Network/target error: retry with bounded backoff; a partial upload is not
restorable because the manifest is written last. On final failure, mark
`Failed`, keep the local snapshot for `backup.local_retain` (default 24 h) for a
manual retry, then delete it. The target may contain orphaned disk objects;
a garbage-collection job removes objects with no manifest after
`backup.orphan_grace` (default 7 days).

### 9.3 Checksum mismatch

Either at backup verification (source snapshot vs target object) or at restore
(manifest vs restored data): `BACKUP_CHECKSUM_MISMATCH`, mark `Invalid`, never
offer it for restore, alert. This is a data-integrity failure, not a retryable
transient.

### 9.4 Partial backup

No manifest, or a manifest without all disks: `BACKUP_PARTIAL`; not restorable.
The UI MUST NOT show it as a valid restore point.

### 9.5 Restore capacity

`RESTORE_CAPACITY` before creating anything: check the target node's NFS free
bytes for the sum of disk sizes (the backup may be smaller than the restored
sparse file's logical size) and vCPU/memory. Restore never overcommits silently.

### 9.6 VM resume fails after pause

Critical. The backup run is `Failed` with `BACKUP_RESUME_FAILED`; the operator
runbook for a stuck paused VM applies
([`docs/OPERATIONS.md`](../../OPERATIONS.md)). No further backups for that VM
until it is Running.

### 9.7 Target key loss

If the encryption key is lost, artifacts are unrecoverable. The key is stored in
the CP encrypted store and backed up with the CP bundle; losing both is
unrecoverable and documented. Key rotation re-wraps the data key; artifacts are
not re-encrypted in place in v1 (new backups use the new key).

## 10. Security

- **In transit:** TLS is required for S3/HTTP and a non-TLS target is refused.
  NFS uses `sec=krb5p` when Kerberos is available; otherwise it is permitted
  only on an isolated storage L2 with a recorded security sign-off
  (`backup.nfs.transport=isolated-l2-exception`). Plaintext NFS on a tenant or
  management network is refused; there is no `allow_plaintext_nfs` bypass.
  An operator-provided tunnel is acceptable where the segment is not isolated.
- **At rest:** S3 server-side encryption (`SSE-S3`/`SSE-KMS`) is required; the
  API refuses `none` for S3. NFS artifacts are encrypted client-side with `age`
  (or an equivalent envelope scheme) using a CP-held key.
- **Key management:** a per-cluster data encryption key, wrapped by the CP
  encryption key, stored in the CP DB; never on the backup target; included in
  the CP backup bundle. Rotation is a CP operation; old artifacts remain
  readable with the old key version.
- **Access control:** backup/restore are admin operations (restore creates
  resources). `DeleteBackup` requires an explicit erasure policy and is audited.
- **Tenant isolation:** a restore may only target the same tenant/project as the
  source VM; cross-tenant restore is refused.
- **Restored VM identity:** a restored VM gets a new `vm_id` and new MACs
  unless the operator requests MAC preservation (then duplicate-MAC checks
  apply). It never reuses the source VM id, to avoid state confusion.
- **No credentials in artifacts:** the manifest excludes tokens, cloud-init
  secrets, and SSH keys unless they are part of the disk; operators are told
  that disk contents are copied verbatim.

## 11. Observability

| Metric (Proposed) | Type | Labels |
|---|---|---|
| `chv_backup_runs_total` | counter | `state`, `reason` |
| `chv_backup_duration_seconds` | histogram | `phase` |
| `chv_backup_pause_seconds` | histogram | `method` (reflink|copy) |
| `chv_backup_bytes_total` | counter | `target_kind` |
| `chv_backup_checksum_failures_total` | counter | — |
| `chv_backup_artifacts` | gauge | `state` (`valid`, `invalid`, `expired`) |
| `chv_restore_duration_seconds` | histogram | `phase` |
| `chv_restore_validations_total` | counter | `result` |
| `chv_backup_target_free_bytes` | gauge | `target_id` |

Logs: run id, VM, snapshot ids, pause duration, target, checksums (digest only),
failure code. Alerts: no successful backup for a policy in 2× interval; any
checksum failure; target free < 10 %; resume failure (page).

## 12. Performance and SLO

| Objective | Target | Notes |
|---|---|---|
| Pause duration (reflink) | ≤ 5 s p99 | Metadata + snapshot creation per disk; measured `paused_at`→`resumed_at` |
| Pause duration (full copy) | = copy time, disclosed | Allowed only with `allow_stop_the_world_snapshot`; the UI shows the measured duration before confirming |
| Backup throughput | ≥ 100 MiB/s per stream to NFS; S3 bounded by link | Not a capacity guarantee |
| **RPO** | = schedule interval; default 24 h, minimum 1 h | Measured as `now − newest Verified backup` per VM; a failed/integrity-failed run extends RPO and alerts |
| **RTO** | ≤ 30 min p95 for a ≤ 100 GiB VM on the same cluster | Restore copy + boot + health check; measured per drill |
| Retention | 30 days default, configurable | Brief §9 Backup DoD |
| Integrity | every backup must reach `Verified` | Checksums + manifest + `fsck -n`; a failure never advances RPO |
| Restore proof | weekly drill per VM + after config change | `RestoreValidated` (scratch boot + health) is required before "restore-proven" and before #654 is un-fenced (D-CL6) |

RPO/RTO are per-VM and reported; the cluster does not claim a single number.

## 13. Rollback

- Backup has no effect on the source VM beyond the pause; cancelling a run
  before export leaves snapshots that are cleaned by retention.
- A restore is additive (new VM/volumes). "Rolling back a restore" = delete the
  restored VM/volumes; the source is untouched.
- A bad manifest/version upgrade: artifacts are versioned (`v:1`); a newer CHV
  refuses an unknown manifest version rather than guessing.
- Disabling `backup.enabled` stops scheduling; existing artifacts remain
  restorable with the same binary.

## 14. Qualification

1. Full backup → restore → boot → health check on a 3-node and a 5-node lane;
   10 restore drills with checksum verification (brief §9 Backup DoD).
2. Pause SLO measured with reflink; a no-reflink export either refuses or
   produces a disclosed stop-the-world run with the measured duration.
3. Failure injection: kill stord mid-snapshot, break the target link mid-export,
   corrupt one artifact byte (checksum mismatch), fill the target, lose the
   encryption key in a drill (expected unrecoverable, documented).
4. Partial backup is never listed as restorable; orphan GC runs.
5. 30-day retention simulation (clock advance) deletes exactly the expired set.
6. Restore capacity refusal leaves no half-created VM.
7. Evidence under `docs/evidence/cluster-1.0/` including the manifest, checksum
   transcript, and boot/health output.

## 15. Open questions

1. S3 in v1 or NFS-only? (Brief recommends NFS first; this spec keeps S3 behind
   the same interface but ships NFS first.)
2. Encryption scheme for NFS artifacts: `age` vs GPG vs a CHV-native envelope.
3. Should validation restore to a dedicated validation node to avoid consuming
   production capacity?
4. Is a 24 h default RPO acceptable for the target SMB profile (RPO 24 h in the
   brief), or should the default be 1 h?
5. Do we need per-disk exclusion at all, given excluding a boot disk is
   invalid?
6. How are cloud-init secrets in the seed ISO handled — copy verbatim, or
   regenerate on restore?
7. Do we snapshot the NFS volume or the underlying file? (File-level snapshot is
   what `prepare_snapshot` does; a volume-level snapshot is a provider feature
   we do not have.)
8. Should restore support a different cluster/storage class after the Volvisor
   sunset?
