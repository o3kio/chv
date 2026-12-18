# ADR-036 — Backup and Restore Architecture

## Status

Proposed — 2026-12-08. Drafted for the `cluster-1.0` program
([brief](../../plans/2026-12-08-chv-cluster-program-brief.md) D8) and its
timeline ([transition plan](../../plans/2026-11-02-multihost-and-volvisor-transition.md)).

Relationship to existing decisions:

- **Replaces the hard fence in** #654: `BACKUP_EXECUTION_FENCED`
  (`crates/chv-controlplane-service/src/backup_worker.rs:14-18`) and the BFF's
  501 `NOT_IMPLEMENTED` responses
  (`crates/chv-webui-bff/src/handlers/backups.rs:14-37`) remain in force until
  the Qualification gates pass; this ADR defines the engine that removes them.
- **Depends on** [ADR-031](031-shared-storage-migration-substrate.md) for raw
  volumes on NFS. The raw snapshot/clone/restore primitives this ADR needs are
  implemented **by E11** as explicit stord RPCs (D-CL9); `chv-volume-backend-v1`
  does not advertise them and E04 does not provide them.
- **Depends on** [ADR-033](033-live-migration-shared-storage.md) only for the
  pause/resume primitive; backup is not migration.
- **Complements** control-plane database backup/replication (ADR-011, ADR-051). This ADR
  backs up **tenant data and VM definitions**; it does not back up the CP
  SQLite database, certificates, or `cluster_identity`. A full disaster
  recovery needs both, and the runbook MUST say so.
- **Extends** [ADR-012](012-disk-migration-precopy.md)'s snapshot boundary and
  does not change migration.

Capability tier: **design-only**. The DB tables, worker, and shipper exist, but
execution is fenced and no restore has ever been validated.

## Context

### 1. Backup is currently a hard-fenced promise

The product exposes backup schedules, jobs, and restore rows
(`cmd/chv-controlplane/migrations/0023_backup_jobs.sql`,
`0024_backups.sql`, `0031_remove_enum_check_constraints.sql`) and a worker
(`crates/chv-controlplane-service/src/backup_worker.rs`), but the worker
hard-fences execution (`BACKUP_EXECUTION_FENCED: bool = true`,
`backup_worker.rs:14-18`). The BFF returns 501 with a stable reason
(`handlers/backups.rs:14-37`) because there is no execution engine, the
off-host ship path was removed, and there is no restore validation;
`DEPLOYMENT-ARCHITECTURE.md` §7 states the same to operators.

The honest current capability is **none**. The fence is correct until a
create → ship → restore → verify path exists; this ADR defines that path and
makes the fence removable only on evidence.

### 2. What already exists, and what does not

Exists:

- `BackupRepository` and the job/schedule/restore tables.
- `BackupWorker` with cron parsing, retry constants, and status updates.
- `backup_shipper.rs`: `s3://`, `nfs://`, and `null` destinations with
  retention deletes (`backup_shipper.rs:292-348`), S3-compatible via
  `aws-sdk-s3` (the shipper comment says CHV only deletes shipped artifacts).
- A volume snapshot entry point in the control plane
  (`crates/chv-controlplane-service/src/lifecycle.rs:1243`) and file-level
  snapshot/clone/restore in `LocalFileBackend`
  (`crates/chv-stord-backends/src/local.rs`).
- ADR-031's requirement that the `nfs` class expose raw snapshot/clone (full
  copy or reflink, probed). **This does not exist yet**; E11 implements it as
  stord RPCs with a snapshot lease (D-CL9), and it is not advertised by
  `chv-volume-backend-v1`.

Does not exist: a consistent snapshot set across a VM's volumes; an artifact
format, manifest, or checksums; a restore that creates new resources; restore
validation; encryption/key management; measured RPO/RTO.

### 3. Consistency is the honest constraint

CHV has no guest agent and no filesystem freeze. Pausing the VM at the
hypervisor gives a **crash-consistent** image: equivalent to pulling the power
at that instant. Application-level consistency (database quiesce, `fsfreeze`,
VSS) needs guest cooperation that does not exist in this program.

The product MUST say "crash-consistent" and must not imply application
consistency; a restored guest may need `fsck` and application recovery.

### 4. The snapshot cannot be the live file

Copying a live raw file while the guest writes produces a torn image. The
snapshot must be a point-in-time copy:

- a filesystem reflink/COW clone (fast, if the export supports it), or
- a full copy performed while the VM is paused.

NFS generally does not support reflink; the fallback full copy is synchronous
and pauses the VM for the duration. That downtime is measured, not hidden. The
backup copy happens **from the snapshot**, so the VM resumes before the upload.

### 5. Restore is the only proof

A backup that has never been restored is a hypothesis. The fence comment says
exactly this (`handlers/backups.rs:20-24`: "Do not remove this fence without an
end-to-end create → ship → restore → verify test"). The lifecycle therefore has
three explicit states (D-CL6): `Uploaded` (bytes durable), `Verified`
(checksums, manifest, `fsck -n`), and `RestoreValidated` (scratch boot and
health). Every backup must reach `Verified`; `RestoreValidated` is mandatory by
a weekly drill per VM, after any policy/config change, and before the backup is
called "restore-proven". The #654 fence is removed only on `RestoreValidated`
evidence.

### 6. Encryption has no key management yet

Artifacts leave the host and may go off-site (S3). There is no KMS, no key
rotation service, and no sealed-key storage in the tree. The design must
therefore define a small, explicit key model and its failure mode (lost key =
unrecoverable backup), rather than pretend a KMS exists.

## Decision

### 1. Scope

A backup captures, for one VM:

- every attached volume's data (raw, point-in-time);
- the VM definition: CPU/memory/hypervisor settings, firmware, devices, NIC
  MAC/IP/network mapping, disk order and boot order;
- the cloud-init/seed disk (it is a volume or file and is part of the VM);
- metadata needed to restore: cluster id, VM id, volume ids, sizes, format,
  CHV/CH versions, snapshot mode, consistency level, timestamps.

It does **not** capture the control-plane database, certificates, or
`cluster_identity`; those are the CP replication/backup unit (ADR-051). A "full DR"
restore requires both and is a documented two-part procedure.

### 2. Consistency model

- **v1 is crash-consistent.** The agent pauses the VM (Cloud Hypervisor
  `pause`), takes a snapshot of every attached volume, then resumes. The
  snapshot set is group-consistent: all volumes are captured at the same pause.
- Guest-assisted application consistency (fs-freeze, VSS, database hooks) is
  **not** offered in v1. It is a future extension that requires an in-guest
  agent and a per-OS contract.
- If any volume snapshot fails, the whole set is discarded (partial snapshots
  deleted), the job fails, and the VM is resumed. A partial set is never
  uploaded as a backup.
- Backup and migration are mutually exclusive for a VM: the job refuses if a
  migration is in flight, and a migration preflight refuses if a backup is
  running (or the backup takes the same per-VM operation lock).

### 3. Snapshot mechanics

For each volume on the `nfs` class (ADR-031):

1. **Preflight the pause window.** Pause the VM and confirm paused only after
   the job has estimated the copy cost: `volume_size / measured_export_throughput`
   for a full copy, plus the snapshot step. If the estimate exceeds
   `max_pause_seconds`, the job MUST refuse (`BACKUP_PAUSE_WINDOW_EXCEEDED`) or
   require an explicitly longer window before pausing. A timeout mid-copy
   resumes the VM and presents **no** partial backup as usable.
2. For each volume, create a snapshot file in a dedicated snapshot directory on
   the export:
   - preferred: filesystem reflink/COW clone, probed per export;
   - fallback: full copy, with the VM paused for the copy;
   - NFSv4.2 `copy_file_range` server-side copy MAY be used when probed; it is
     still synchronous.
3. Record `snapshot_mode = reflink | full_copy | server_copy` in the manifest.
4. Resume the VM.
5. Copy/stream the snapshots to the backup target (NFS or S3) while the VM
   runs.
6. Verify checksums on the target and write the manifest (`Verified`); run the
   scheduled restore drill (`RestoreValidated`); then delete the transient
   snapshots (retain on failure for a bounded retry).

Downtime is the pause + snapshot creation only. With reflink it is
sub-second; with full copy it is `volume_size / throughput`, which can be
minutes or hours. The job MUST publish which mode it used and the measured
pause, so the operator can choose a schedule/window.

The snapshot is not a user-facing volume snapshot and is not retained as one;
ADR-031's snapshot/clone API is reused only as the mechanism.

### 4. Artifact format

One backup = one manifest + one object per volume.

- **Manifest** (JSON, versioned `backup_manifest_version`): `backup_id`,
  `cluster_id`, `vm_id`, `created_at`, `consistency = crash`, `snapshot_mode`,
  `source_node_id`, `chv_version`, `ch_version`, VM definition, and a list of
  volumes `{volume_id, size_bytes, format, sha256, object_key}`.
- **Volume object**: the raw image bytes, optionally compressed (v1: no
  compression; disk images are mostly incompressible and compression costs CPU
  and restore time), encrypted (§6). Object key is deterministic:
  `{cluster_id}/{vm_id}/{backup_id}/{volume_id}.raw[.enc]`.
- **Checksums**: SHA-256 per volume and a SHA-256 over the manifest. Verified
  on upload and again on restore. A mismatch fails the job/restore; it is never
  a warning.
- **Idempotency**: `backup_id` is **deterministic**:
  `bk-{vm_id}-{window_start_utc}-{policy_rev}` (D-CL6). Re-running the same job
  with the same id is idempotent on the target (existing object with the same
  checksum is reused; a different checksum is a conflict). Each attempt also
  gets an internal `run_id` (ULID) for logs and retries; it is never used as the
  object identity.

The manifest is the authority for restore. An object without a manifest is
garbage and is reported, not guessed at.

### 5. Targets

- **NFS is the primary target** (an export distinct from the VM data export;
  the same NAS may host both paths, but the backup path MUST be separately
  quota'd and monitored).
- **S3-compatible is supported** through the same `BackupTarget` interface,
  using the existing `s3://` parsing and credentials
  (`backup_shipper.rs:292-348`).
- The target MUST NOT be the same filesystem path as the live volumes; a
  backup on the volume it protects is not a backup.
- Local-disk-only targets are not a backup target (they die with the host); the
  `null` shipper remains a test double.
- Retention (`retain_count`/`retain_days` per schedule) is enforced by the
  shipper's delete path; every deletion is audited. Object-lock/immutability is
  recommended for S3 but not required in v1.

### 6. Encryption and key management

- **In transit:** S3/HTTP requires HTTPS/TLS and a target without TLS is
  refused. NFS requires `sec=krb5p` when the site has Kerberos; otherwise it is
  permitted only on an isolated storage L2/L3 (ADR-032 role `storage`) with a
  recorded security sign-off (`backup.nfs.transport=isolated-l2-exception`).
  Plaintext NFS over a shared tenant or management network is refused. The TLS
  rule applies to HTTP(S) targets; it is not a requirement an NFS export can
  satisfy (D-CL7).
- **At rest:** every artifact MUST be encrypted before it leaves the host.
  Client-side envelope encryption is the default, so the target never sees
  plaintext. S3 SSE (SSE-S3/SSE-KMS) is defence in depth, not a substitute.
- **Key model (proposed):** an operator-provided key file (or secret ref);
  per-backup data keys (AES-256-GCM) wrapped by the master key; the manifest
  records `key_id` and the wrap algorithm, never the key. Rotation re-wraps
  data keys; old backups stay decryptable until re-wrapped.
- **Key location:** key material MUST NOT be stored with the backup, in the
  same bucket/export, or in plaintext in the CP database; use the existing
  secret-ref mechanism.
- **Failure mode:** a lost key means the backup is unrecoverable. This is
  stated in the runbook and UI; there is no recovery backdoor.
- `docs/ops/backup-key-management.md` (proposed) covers generation, storage,
  rotation, escrow, and destruction.

### 7. Restore

Restore **always creates new resources; it never overwrites**.

1. Operator selects a backup and a target (v1 restores within the same
   `cluster_id`, on the same or a different host).
2. The control plane validates the manifest, `cluster_id`, and every checksum
   before creating anything.
3. New `volume_id`s and new files are created (never the original paths); the
   VM is registered as a **new** VM id (or explicit `restore_of` link), stopped,
   with a new MAC/IP by default to avoid colliding with the original.
4. The operator starts the restored VM; the original VM, volumes, and backups
   are untouched. To "replace" an original, delete it after verifying the
   restore. There is no in-place restore or automatic replacement.

Restore to a different cluster, cross-version restore, and file-level
(selective) restore are deferred. v1 restores whole VMs from a compatible
manifest.

### 8. Validation states and mandatory restore drill

A backup is not usable merely because it uploaded. States are explicit
(D-CL6):

- `Uploaded` — bytes durable at the target.
- `Verified` — manifest and per-volume SHA-256 recomputed, `fsck -n` (read-only)
  passed. **Every** backup must reach this state; a failure marks it
  `FailedValidation`, retains the artifact for diagnosis, alerts, and does not
  advance the RPO watermark.
- `RestoreValidated` — a scratch restore with new IDs booted on an isolated
  scratch network and passed health checks. Required by a weekly drill per VM,
  after any policy/config change, and before a backup is called
  "restore-proven"; the un-fencing of #654 requires it, including the seed disk.

Scratch resources are destroyed after validation; failures are retained for a
bounded time. The restore path NEVER overwrites the source VM or its volumes;
it always creates new resources.

### 9. RPO and RTO

- **RPO** = the schedule interval, bounded by the last **`Verified`** backup
  (integrity proven). A backup that uploaded but failed verification does not
  reset the RPO clock. `RestoreValidated` is a separate, stronger claim used by
  the drill and the #654 decision; it is not required to advance the RPO
  watermark. The UI reports `chv_backup_rpo_seconds` and alerts when it exceeds
  the schedule's objective.
- **RTO** = measured restore time for a reference dataset (manifest + volumes +
  validation), recorded per restore. It is published as a measured
  distribution, not a promise.
- Both are recorded in the qualification evidence and in the release notes.
  "Backup exists" is not an RPO claim; "restore completed" is not an RTO claim
  until measured.

### 10. Un-fencing #654

The fence and the 501 stay until the Qualification gates pass end to end. The switch is:

1. `BACKUP_EXECUTION_FENCED` removed only when create → ship → restore →
   verify passes on both NFS and S3.
2. The BFF backup/restore routes return real results only after the same gate;
   until then they keep returning `NOT_IMPLEMENTED`.
3. The DB schema already exists; new columns (manifest version, checksum,
   validation status, encryption key id) are additive migrations.
4. Existing `Pending`/`Running` rows from the fenced era are reconciled: no job
   is silently marked successful; they are failed with a reason and can be
   re-run.

### 11. What is not claimed

- No application-consistent backup (guest hooks are future work).
- No incremental or forever-incremental backup; no changed-block tracking
  (CBT). v1 is full backup only.
- No deduplication, no compression, no cross-cluster restore.
- No backup of the control-plane database under this ADR.
- No in-place restore or overwrite.
- No zero-downtime backup claim; the pause and the snapshot mode are measured
  and published.
- No backup target on the live volume's filesystem.

## Consequences

### Positive

- A real, tested backup path instead of a 501 and a fence.
- Crash consistency is stated honestly, with a measured pause and snapshot
  mode.
- Restore validation catches corrupt artifacts before an incident, not during
  one.
- New-resource restore removes the most dangerous restore failure
  (overwriting the original).
- Encryption and key management are explicit, including the lost-key outcome.
- Reuses the existing job/schedule tables, worker, shipper, and snapshot
  primitive.

### Negative

- Full backups are expensive: storage, network, and a full read-back for
  validation. A 1 TiB VM costs ~2 TiB of I/O per backup.
- Without reflink, the pause equals the volume copy time, so large VMs need a
  window or accept long downtime.
- No incremental means the RPO/cost trade-off is coarse.
- Client-side key management is operator work; a lost key is unrecoverable.
- Restore creates new MAC/IP by default, so applications with hard-coded
  identity need manual adjustment.
- The 501 fence stays until the full path is proven, which may be several
  releases.

### Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Torn snapshot because the VM was not actually paused | Medium | Critical (unusable backup) | Confirm pause before snapshot; group snapshot; validation catches it |
| Backup reported successful but restore fails | High (without validation) | Critical | Mandatory restore validation; `FailedValidation` is not success; RPO clock only on validated |
| Key lost or not escrowed | Medium | Critical (unrecoverable) | Key-management doc; escrow requirement; rotation drill; UI warning |
| Artifact corruption in transit/at rest | Medium | High | SHA-256 end to end; re-verify on restore; `fsck -n` |
| Backup target fills the data export | Medium | High (VM outage) | Separate path/quota; capacity monitoring; retention; preflight watermark |
| Full-copy pause exceeds the window | Medium | Medium | Publish snapshot mode and pause; schedule windows; prefer reflink exports |
| Restore collides with the original MAC/IP | Medium | Medium | New MAC/IP by default; isolated validation network; explicit override |
| Backup runs during migration/snapshot | Medium | High | Per-VM operation lock; both sides refuse |
| Retention deletes the last good backup | Low | Critical | Keep at least one `Verified` backup (and one `RestoreValidated` from the drill); deletion audit; object-lock recommended |
| #654 fence removed without the full gate | Low | Critical | Gate checklist; release blocker; keep the constant until evidence exists |

## Alternatives considered

| Alternative | Why rejected |
|---|---|
| Application-consistent backup via guest agent now | No guest agent, no per-OS contract; would gate the program on in-guest work. Crash-consistent v1 is honest. |
| Incremental / CBT backup | Needs reliable dirty tracking that stord cannot observe (the same gap as #394); full backups are the only correct v1. |
| NFS server-side snapshot as the backup | Not portable across NAS vendors and not exposed by the mount; the artifact must be self-contained. |
| Copy the live file without pausing | Torn image; the finalize digest would catch some cases but the result is still not a valid backup. |
| In-place restore | One mistake destroys the only copy; new-resource restore is the safety property. |
| Local disk as the backup target | Dies with the host; not a backup. |
| Dedupe/compression in v1 | Extra CPU, format complexity, and restore dependencies for marginal gain on raw disk images. |
| Built-in KMS | A new service and a new operational dependency; operator-provided keys + secret refs are proportionate. |
| Rely on S3 SSE only | The target would see plaintext at rest/ingest; client-side encryption is the default. |
| Manual restore drills instead of per-job validation | Drills do not run often enough; every backup must prove itself. |

## Implementation plan

Mapped to the program waves (brief §6). Backup is Wave 6, after Wave 3
snapshots and Wave 4 NFS.

**Wave 0 — Contract and keys**

- Manifest schema (`backup_manifest_version`), artifact key layout, checksum
  rules.
- Proposed additive migrations: `backup_jobs.manifest_version`,
  `backup_jobs.checksum`, `backup_jobs.validation_status`,
  `backup_jobs.encryption_key_id`, `backup_artifacts`.
- Config: target (NFS/S3), separate backup path, key file/secret ref, retention,
  validation mode, pause window.
- Key-management document and generation/rotation tooling.

**Wave 3 — Snapshot primitive**

- Probe reflink/COW and NFSv4.2 server copy per export; expose
  `snapshot_mode`; raw only. Reuse/extend the ADR-031 snapshot/clone path.

**Wave 6 — Engine**

- Un-fence `BackupWorker`: pause → group snapshot → resume → upload →
  checksums → manifest → validate → retain. Restore validates
  manifest/checksums, creates new volumes/VM, optionally boots isolated, and
  never overwrites.
- Retention through the existing shipper with audited deletions; NFS first, S3
  through the same trait, both qualified before un-fencing.
- `chvctl backup/restore`; WebUI shows manifest, validation status, RPO, and
  per-job pause/snapshot mode.

**Wave 7 — HA/DR integration**

- The DR runbook combines CP restore/promotion (ADR-051) with tenant restore (this
  ADR); a drill validates the combined procedure.

**Wave 8 — Qualification**

- Crash-consistency, corruption, key loss, retention, RPO/RTO measurement, and
  a full DR drill.

## Qualification gates

Evidence artifacts under `docs/evidence/cluster-1.0/036-backup-restore/`.

1. **Crash-consistent backup**: a running VM writes a known pattern; backup
   pauses/snapshots/resumes; restore into a new VM; `fsck -n` clean, pattern
   present up to the pause, guest boots, original untouched.
2. **Multi-volume group**: two data volumes plus a seed disk; all captured at
   one pause; restored set is mutually consistent (same pause timestamp in the
   manifest).
3. **Pause measurement**: reflink and full-copy modes measured; the job records
   `snapshot_mode` and pause duration; docs match the measurement.
4. **Restore creates new resources**: new volume ids/paths and a new VM id;
   original files and rows are byte-identical before/after; no overwrite path
   exists.
5. **Validation catches corruption**: flip a byte in a shipped artifact; the
   job marks `FailedValidation`, alerts, and does not reset the RPO clock; the
   restore refuses the checksum.
6. **Validation states**: a backup reaches `Uploaded` but fails checksum → not
   `Verified`, RPO unchanged. A `Verified` backup without a drill is not
   reported as "restore-proven". A drill restores with new IDs, boots, passes
   health, and produces `RestoreValidated`; the weekly cadence and the
   after-config-change rule are both exercised.
7. **Key handling**: artifacts contain no plaintext; a wrong/missing key fails
   cleanly with a typed error; rotation re-wraps and old backups still restore;
   key loss is documented as unrecoverable.
8. **Targets**: NFS and S3 both pass gates 1–7; retention deletes only expired
   artifacts and audits every delete; at least one `Verified` backup is always
   retained, plus one `RestoreValidated` artifact.
9. **Encryption in transit**: S3 uses TLS and a non-TLS S3 target is refused;
   NFS uses `sec=krb5p` or a signed isolated-L2 exception; a plaintext
   tenant-network mount is refused.
10. **No-reflink large volume**: a volume whose full copy cannot fit
    `max_pause_seconds` is refused or requires an explicit longer window before
    pausing; a simulated mid-copy timeout resumes the VM and produces no
    `Uploaded`/`Verified` artifact.
11. **Deterministic idempotency**: re-running the same `backup_id` reuses a
    matching object and conflicts on a different checksum; the `run_id` differs
    per attempt and never changes object identity.
12. **Concurrency**: backup refuses while a migration/snapshot is in flight;
    migration preflight refuses while a backup holds the VM lock; no torn set.
13. **RPO/RTO**: over at least 20 scheduled jobs, `chv_backup_rpo_seconds`
    matches the schedule and alerts on breach; restore RTO is measured and
    published for a reference dataset.
14. **Full DR drill**: restore/promote the CP database (ADR-051) plus tenant VMs
    (this ADR) into a rebuilt cluster; documented order, measured total time,
    and a per-step result.
15. **Fence removal**: with gates 1–14 green on both targets, remove
    `BACKUP_EXECUTION_FENCED` and switch the BFF routes from 501 to real
    results; a regression test asserts the fence is gone only with the
    evidence, including at least one `RestoreValidated` artifact with the seed
    disk.

## Related documents

- [ADR-031 — Shared-Storage Migration Substrate](031-shared-storage-migration-substrate.md); [ADR-033 — Live Migration on Shared Storage](033-live-migration-shared-storage.md); [ADR-035 — Rolling Upgrade and Cluster Compatibility](035-rolling-upgrade-and-cluster-compatibility.md)
- [ADR-051 — Active-Passive Control-Plane SQLite Replication and Recovery](051-active-passive-control-plane-replication.md) (CP replication/backup unit)
- [ADR-030 — Cluster Topology and Control-Plane Availability](030-cluster-topology-and-control-plane-availability.md) (membership/identity; availability model amended by ADR-051)
- [ADR-011 — Single-Node Control Plane with SQLite](011-single-node-controlplane.md) (pre-migration `.bak`); [ADR-012 — Block-Level Disk Migration](012-disk-migration-precopy.md)
- [`../../plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §4 D8, §6 Wave 6, §12
- [`../../DEPLOYMENT-ARCHITECTURE.md`](../../DEPLOYMENT-ARCHITECTURE.md) §7
  (backup fence statement)
- `crates/chv-controlplane-service/src/backup_worker.rs:14-18` (#654 fence)
- `crates/chv-controlplane-service/src/backup_shipper.rs:292-348`
  (`s3://`, `nfs://`, `null`, retention)
- `crates/chv-webui-bff/src/handlers/backups.rs:14-37` (501 reason)
- `crates/chv-controlplane-service/src/lifecycle.rs:1243` (`snapshot_volume`)
- `crates/chv-stord-backends/src/local.rs` (file snapshot/clone/restore)
- `cmd/chv-controlplane/migrations/0023_backup_jobs.sql`,
  `0024_backups.sql`, `0031_remove_enum_check_constraints.sql`
- `docs/ops/backup-key-management.md` (proposed key-management runbook)
- `docs/specs/cluster/backup-restore-spec.md` (specification, same program)
