# CHV Backup/Restore v1
**Status:** Proposed — 2026-12-08
**Consumers:** `chv-controlplane-service`, `chv-webui-bff` (`crates/chv-webui-bff/src/handlers/backups.rs`), `chv-agent-core` (pause/snapshot orchestration), `chv-stord` (raw volume snapshots), `chvctl`, operators, restore-drill automation
**Authority:** ADR-036 (backup and restore architecture), using the snapshot primitives from ADR-012 and the `nfs` class from ADR-031

## 1. Purpose and scope

This contract defines crash-consistent, full backups of VMs on shared storage,
their manifest, their export to an NFS or S3 target, the never-in-place restore
path, and the mandatory restore validation.

In scope:

- backup job shape (`vm_id`, schedule, retention, target, consistency,
  encryption);
- the backup manifest and its checksums;
- restore request and the validation job;
- RPO/RTO fields and how they are measured;
- idempotency of backup and restore;
- the typed error set.

Out of scope:

- incremental backups, changed-block tracking, and application-consistent
  hooks (v1 is crash-consistent `pause → snapshot → resume`);
- backup of local-storage volumes (only `nfs`/shared volumes are backed up in
  v1; a local-storage VM is refused at job creation);
- backup of the control-plane database and PKI. Those are covered by ADR-051
  and [`chv-control-plane-replication-v1`](chv-control-plane-replication-v1.md),
  not by this contract;
- tenant self-service restore portals.

**Current state:** every backup/restore route is fenced with HTTP 501
(`BACKUP_NOT_IMPLEMENTED`, #654). There is no execution engine and no restore
validation. This contract describes the target; the fence MUST NOT be removed
until E11's acceptance criteria pass. A route that promises an engine it cannot
run is worse than an explicit 501.

## 2. Normative terms

The key words **MUST**, **MUST NOT**, **SHOULD**, and **MAY** are normative.

| Term | Meaning |
|---|---|
| Backup window | A scheduled instant plus a bounded execution interval. |
| Backup id | Deterministic identity derived from `(vm_id, window_start, attempt-independent inputs)`. |
| Consistency | `pause` in v1: VM paused, disks quiesced, snapshot taken, VM resumed. |
| Manifest | The durable record of exactly what was captured and how to verify it. |
| Target | The NFS export or S3 bucket receiving the backup. |
| Restore | Creating a **new** volume set and VM from a manifest. Never in place. |
| Validation job | A restore into a scratch VM that must boot and pass health checks. |
| RPO | Recovery point objective: the maximum acceptable data loss, equal to the schedule interval in v1. |
| RTO | Recovery time objective: measured time from restore request to validated running VM. |

## 3. Wire/API shape

### 3.1 Backup job

```json
{"job_id":"job-1","vm_id":"vm-123","enabled":true,
 "schedule":{"cron":"0 2 * * *","timezone":"UTC"},"retention":{"count":30,"days":30},
 "target":{"kind":"nfs","ref":"bk-nfs-1","path":"/backups/chv"},"consistency":"pause",
 "encryption":{"enabled":true,"key_ref":"secret://backup/key-1","algorithm":"aes-256-gcm"},
 "validation":{"restore_drill":"weekly","boot_timeout_seconds":300}}
```

Field rules:

| Field | Rule |
|---|---|
| `vm_id` | Must be a VM whose disks are all on the `nfs` class. Otherwise `Unimplemented` at creation. |
| `schedule.cron` | Standard 5-field cron, UTC by default. |
| `retention` | At least one bound (`count` or `days`) MUST be set. |
| `target.kind` | `nfs` or `s3`. |
| `target.ref` | A secret-free reference resolved by the agent/CP; no inline credentials. |
| `consistency` | `pause` only in v1. `app` is a future extension and is refused. |
| `encryption` | Required in v1. `enabled=false` is `InvalidArgument` for production. |
| `key_ref` | Resolved at run time; a missing key is a typed refusal, not a silent unencrypted backup. |

### 3.2 Manifest

```json
{"backup_id":"bk-vm-123-20261208T0200Z-3","vm_id":"vm-123","consistency":"pause",
 "created_at":"2026-12-08T02:00:14Z","window_start":"2026-12-08T02:00:00Z",
 "chv_version":"0.5.0","vm_spec_digest":"sha256:...",
 "encryption":{"algorithm":"aes-256-gcm","key_id":"key-1"},
 "volumes":[
   {"volume_id":"vol-root","size_bytes":34359738368,"image_type":"raw",
    "checksum":{"alg":"sha256","value":"..."},"object":"volumes/vol-root.raw.enc"},
   {"volume_id":"vol-seed","size_bytes":1073741824,"image_type":"raw",
    "checksum":{"alg":"sha256","value":"..."},"object":"volumes/vol-seed.raw.enc"}],
 "total_bytes":35433480192,"completed_at":"2026-12-08T02:03:41Z",
 "status":"complete|partial|failed","tool_versions":{"chv_agent":"0.5.0","chv_stord":"0.5.0"}}
```

Rules:

1. The manifest MUST be written to the target **last**, after every volume
   object and its checksum. A manifest exists only for a complete backup.
2. A partially written backup leaves no manifest and is reported as
   `BACKUP_PARTIAL`.
3. Checksums are computed over the plaintext bytes before encryption, and the
   encrypted object integrity is verified separately after upload.
4. The manifest records `image_type`; a restore MUST NOT reinterpret raw as
   qcow2.
5. The cloud-init seed disk is part of the manifest. A restore that loses it
   produces an unbootable VM.

### 3.3 Restore

`POST /v1/backups/{backup_id}/restores`:

```json
{"backup_id":"bk-vm-123-20261208T0200Z-3","target_vm_name":"vm-123-restored",
 "target_node_id":"node-b","operation_id":"op-01J...","validate":true}
```

Rules:

1. **Never in place.** A restore MUST create new volume ids and a new VM id.
   Overwriting the source VM or its volumes is forbidden, even with `force`.
2. `target_vm_name` MUST NOT collide with an existing VM; a collision is a
   refusal, not a rename.
3. The target node MUST advertise `nfs` and have capacity.
4. `validate=true` queues a validation job; v1 requires it for the restore to
   be considered done.
5. The restored VM is created stopped unless `start_after_restore` is set;
   starting it is part of the validation job.

### 3.4 Validation job

1. Create the scratch VM from the manifest on a scratch network (no tenant
   L2 reachability, or an operator-specified isolated network).
2. Boot with a bounded timeout.
3. Pass the operator-declared health check (guest agent ping or an application
   probe). A boot without a health signal is not a pass.
4. Destroy the scratch VM and volumes on success, or retain them for
   inspection on failure.
5. Record: boot time, health-check result, checksum verification result, and
   the manifest digest.

## 4. Data model and invariants

1. `backup_jobs` and `backup_history` already exist
   (`cmd/chv-controlplane/migrations/0023_backup_jobs.sql`,
   `0024_backups.sql`). v1 adds manifest metadata: `backup_id` (deterministic),
   `manifest_digest`, `target_ref`, `encryption_key_id`, `validation_status`.
2. `backup_id` is derived deterministically:
   `bk-<vm_id>-<window_start_utc>-<policy_rev>`, where `window_start_utc` is the
   UTC basic-format instant (`20261208T0200Z`) and `policy_rev` is the backup
   policy revision. The derivation MUST NOT include attempt counters, random
   values, or the executing node, so a retry after a crash targets the same
   object. Each attempt carries a separate `run_id` (ULID) for logs only.
3. Exactly one manifest per `backup_id`. Uploading a second manifest for the
   same id is an `IDEMPOTENCY_CONFLICT`, not an overwrite.
4. Retention deletes manifests and objects together; an object without a
   manifest is garbage collected, a manifest without all objects is
   `BACKUP_PARTIAL`.
5. A backup MUST NOT run concurrently with a migration of the same VM, and a
   migration MUST NOT start while a backup is in its pause window.
6. The pause window MUST be bounded (default 120 s). Before pausing, the job
   MUST estimate the snapshot cost from volume size and measured export
   throughput; if it cannot fit, it refuses (`BACKUP_PAUSE_WINDOW_EXCEEDED`) or
   requires an explicitly longer window. Exceeding the bound resumes the VM and
   fails the backup without publishing a partial artifact.
7. A restore MUST NOT reuse an existing volume id, even if that volume is
   empty.
8. Lifecycle states are `Uploaded` → `Verified` → `RestoreValidated` (D-CL6).
   RPO advances only on `Verified`; `RestoreValidated` is required by the
   weekly drill, after config changes, and before #654 is un-fenced.

## 5. Error codes and mapping

| Contract code | Condition | `ChvError` | Retry |
|---|---|---|---|
| `BACKUP_TARGET_UNREACHABLE` | Target export/bucket unavailable or credentials rejected | `BackendUnavailable` / `AccessDenied` | Bounded (transport) / no (auth) |
| `BACKUP_CHECKSUM_MISMATCH` | Manifest or object checksum differs | `Conflict` | No; backup is invalid |
| `BACKUP_PARTIAL` | Some objects missing or manifest absent | `Conflict` | No; re-run the window |
| `BACKUP_VM_NOT_ELIGIBLE` | VM is on local disk/qcow2/Volvisor, or otherwise not backed up in v1 | `FailedPrecondition` | No |
| `BACKUP_PAUSE_WINDOW_EXCEEDED` | Estimated snapshot cost exceeds `max_pause_seconds` and no longer window is authorized | `FailedPrecondition` | No; operator may authorize a window |
| `BACKUP_CAPACITY_EXHAUSTED` | Target lacks space for the artifact set | `ResourceExhausted` | No until cleanup |
| `BACKUP_RESUME_FAILED` | The VM did not resume after the snapshot window | `Internal` | No; operator runbook |
| `BACKUP_TRANSPORT_UNQUALIFIED` | NFS target is neither `sec=krb5p` nor a signed isolated-L2 exception; or S3 target lacks TLS | `FailedPrecondition` | No |
| `RESTORE_CAPACITY` | Target node or export lacks space for the restored set | `ResourceExhausted` | No |
| `RESTORE_VALIDATION_FAILED` | Scratch VM did not boot or failed health check | `Conflict` | No; operator inspects |
| `RESTORE_IN_PLACE_FORBIDDEN` | Request targets the source VM or its volumes | `InvalidArgument` | No |
| `RESTORE_NODE_REQUIRED` | Restore target node is not specified or not schedulable | `FailedPrecondition` | No |
| `ENCRYPTION_KEY_MISSING` | `key_ref` cannot be resolved | `AccessDenied` | No until fixed |
| `IDEMPOTENCY_CONFLICT` | Same `backup_id` with a different checksum or manifest | `Conflict` | No |

Rules: a checksum mismatch MUST quarantine the backup id (mark invalid) and
MUST NOT be retried against the same manifest. `BACKUP_TARGET_UNREACHABLE`
does not fail the job permanently; the next window is independent.
`RESTORE_VALIDATION_FAILED` leaves the scratch artifacts for inspection.

## 6. Idempotency and retries

1. Backup identity is the window, not the attempt. A retry of the same window
   reuses `backup_id` and resumes or replaces incomplete objects under the
   same id; it never creates a second manifest.
2. Re-running a completed window is a no-op that returns the existing
   manifest.
3. Restore carries `operation_id`. A replay returns the same new VM and volume
   ids; it MUST NOT create a second copy.
4. A crash during upload is recovered by listing the target prefix for the
   `backup_id` and verifying checksums, not by blindly re-uploading.
5. A crash during restore is recovered by inspecting created volume ids for the
   `operation_id`; partial volumes are either adopted or destroyed per the
   recorded intent, never left ambiguous.
6. Validation jobs are idempotent per `(backup_id, validation_attempt)`;
   re-running a passed validation is a no-op.

## 7. Compatibility and versioning

1. The manifest is versioned. v1 readers MUST refuse a manifest with an
   unknown major version rather than partially restore it.
2. Manifest fields are additive; a restore MUST ignore unknown fields it does
   not need and MUST refuse if an unknown field is required for correctness
   (for example a new encryption algorithm).
3. Backup and restore across CHV minor versions is supported within the N-1
   window (`chv-cluster-compatibility-matrix-v1`); across majors it is not
   claimed.
4. Encryption algorithm changes require a new manifest version, because the
   restore path must know how to decrypt.
5. The `backup` feature token gates the routes; a node or CP without it keeps
   the 501 fence.

## 8. Security

1. Backup targets hold full tenant data. Access MUST be least-privilege and
   scoped per target; credentials are secret references, never inline.
2. Encryption is required at rest. In transit, S3/HTTP requires TLS and a
   target without TLS is refused. NFS requires `sec=krb5p` when Kerberos is
   available; otherwise it is permitted only on an isolated storage L2 with
   client-side encryption at rest and a recorded security sign-off
   (`backup.nfs.transport=isolated-l2-exception`). A plaintext NFS mount on a
   tenant or management network is refused (D-CL7).
3. Key separation: the backup key MUST NOT be the credential-encryption key or
   the migration signing secret.
4. Manifests contain volume ids, sizes, and checksums but no secret material.
5. Restores are privileged operations and MUST be audited with actor, source
   backup id, target VM, and node.
6. A validation scratch VM MUST NOT be attached to a tenant L2 by default;
   that would expose production traffic to a restored, unpatched guest.

## 9. Observability

| Metric | Type | Labels |
|---|---|---|
| `chv_backup_runs_total` | counter | `result` |
| `chv_backup_duration_seconds` | histogram | `target_kind` |
| `chv_backup_bytes_total` | counter | `target_kind` |
| `chv_backup_pause_window_seconds` | histogram | — |
| `chv_backup_last_success_age_seconds` | gauge | `job_id` |
| `chv_restore_duration_seconds` | histogram | `result` |
| `chv_restore_validation_total` | counter | `result` |
| `chv_backup_rpo_violations_total` | counter | `job_id` |

RPO/RTO fields (required on every job and on the cluster status):

```json
{"rpo_target_seconds": 86400, "measured_rpo_seconds": 86120,
 "rto_target_seconds": 14400, "measured_rto_seconds": 1830,
 "last_verified_restore_at": "2026-12-07T03:10:00Z"}
```

`measured_rpo` is the observed gap between the newest complete manifest and
`now`. `measured_rto` is the last validation job's request-to-healthy time.
Both MUST be measured, not declared. A job whose measured RPO exceeds target
raises an alert.

## 10. Examples

Job creation refusal for local storage:

```json
{"code":"UNIMPLEMENTED","vm_id":"vm-77",
 "message":"backup v1 supports nfs-class volumes only; vm-77 has a local
 volume vol-3"}
```

Checksum mismatch:

```json
{"code":"BACKUP_CHECKSUM_MISMATCH","backup_id":"bk-vm-123-20261208T0200Z-3",
 "volume_id":"vol-root","expected":"sha256:ab..","observed":"sha256:cd.."}
```

Partial backup:

```json
{"code":"BACKUP_PARTIAL","backup_id":"bk-vm-123-20261208T0200Z-3",
 "missing_objects":["volumes/vol-seed.raw.enc"],
 "message":"no manifest written; the window will be retried"}
```

Successful validation:

```json
{"backup_id":"bk-vm-123-20261208T0200Z-3","validation":"passed",
 "boot_seconds":41,"health_check":"guest-agent-ping ok",
 "restore_seconds":1830,"scratch_vm":"vm-123-validate-1",
 "scratch_destroyed":true}
```

## 11. Open questions

1. S3 in v1 or NFS first? The brief recommends NFS first behind the same
   interface; the contract keeps both kinds but E11 may ship NFS only.
2. Retention interaction with legal hold / immutability (object lock). Not in
   v1, but the manifest should carry a `retention_lock` field later.
3. Where does encryption happen — agent-side before upload, or target-side?
   Agent-side is required for "encrypted at rest" to be true of the object.
4. Restore to a different cluster: out of scope, but the manifest is portable
   in principle. Does v1 forbid it explicitly?
5. Validation health check: guest-agent ping is weak for a VM without the
   optional monitor agent. Is a TCP port probe acceptable, and for which
   workload profiles?
6. Who owns backup scheduling when the CP is down — the CP only, or a
   node-local fallback? v1: CP only; a CP outage delays backups and is an
   RPO risk that must be documented.
