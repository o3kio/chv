# Control-Plane Replication Spec

**Status:** Proposed — 2026-12-18
**Owner:** `chv-controlplane-service` (replication coordinator, snapshots, S3 upload, status) and `chv-controlplane-store` (SQLite capture/snapshot state and replication metadata)
**Authority:** [ADR-051](../adr/051-active-passive-control-plane-replication.md) (active-passive SQLite replication and recovery), amending [ADR-011](../adr/011-single-node-controlplane.md) and [ADR-030](../adr/030-cluster-topology-and-control-plane-availability.md); transport by [ADR-029](../adr/029-multi-host-dispatch.md)
**Contract:** [`chv-control-plane-replication-v1`](../contracts/chv-control-plane-replication-v1.md)
**Program:** [`docs/plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) (Wave 7, E14), amended by this spec and its ADR.
**Capability tier:** design-only. No implementation or capability claim exists today.

## 1. Purpose

Define how the active `chv-controlplane` SQLite database is replicated to a
passive second host, verified and snapshotted for rollback, optionally uploaded
to S3-compatible storage, and restored/promoted manually under a fenced
authority handoff.

The active control plane remains the sole SQLite writer. The passive host
receives immutable encrypted artifacts through a node agent; it does not run a
second active control plane, does not serve API/gRPC requests, and does not
accept SQLite writes. Recovery is an explicit operator action with a durable
`cluster_epoch` increment and new `cp_instance_id`.

## 2. Scope

- Deterministic peer selection and passive artifact store on a second host.
- SQLite-consistent periodic snapshot bundles (database, credential key, CA/CP
  certificates, cluster identity) encrypted client-side before leaving the
  active host.
- Continuous checkpoint/WAL-aware commit-ordered replication stream with
  durable peer acknowledgements and monotonic `(generation, position)`.
- Optional S3-compatible upload of verified encrypted snapshot bundles
  (disabled by default; `required` switch reserved for later).
- Restore/rollback and manual fenced promotion via
  `chv-controlplane adopt --new-instance`.
- Read-only sync status API, CLI, metrics, audit, and WebUI indicator.
- Prerequisite cluster identity/epoch/agent trust behavior from ADR-030.

## 3. Non-goals

- Automatic failover, leader election, quorum-based promotion, or a second
  active control plane.
- Active-active/multi-writer SQLite, shared SQLite on NFS, or a consensus
  database.
- Host VM HA-lite, BMC/IPMI/Redfish fencing, or automatic VM restart (the
  superseded ADR-034/E12 direction).
- Tenant VM/volume backup/restore, tenant `backup_jobs`/`backup_schedules`
  tables, or the `/v1/backups/**` tenant route fence (ADR-036/E11).
- Multi-site/cross-cluster DR, guest application consistency, or zero RPO/RTO.
- Reusing `[ha]`/`[backup]` feature gates or the delete-only tenant
  `BackupShipper` trait as the CP replication gate/interface.

## 4. Terminology

| Term | Meaning |
|---|---|
| Active control plane | The single `chv-controlplane` process that owns the SQLite writer and serves API/gRPC. |
| Passive peer | An enrolled node agent that stores encrypted replication artifacts and acknowledges durable receipt; never a serving CP. |
| Artifact | Immutable encrypted snapshot bundle or stream segment with a manifest, checksums, generation, and position. |
| Generation | Monotonic integer incremented at each base snapshot boundary, especially schema migration or checkpoint/WAL retention boundary. |
| Position | Monotonic, commit-ordered capture position within a generation. `(generation, position)` uniquely names a replicated state. |
| Durable ack | Peer acknowledgement after receipt, checksum/framing verification, temp write, `fsync`, atomic rename, and directory `fsync`. |
| Snapshot bundle | Verified encrypted archive containing DB, `/etc/chv/encryption.key`, configured CA/CP certs/keys, and cluster identity. |
| Recovery key | Separate 32-byte key used to unwrap bundle data keys; never stored inside the bundle or uploaded to S3. |
| Promotion | Offline fenced restore that increments `cluster_epoch` and mints a new `cp_instance_id` before serving. |
| Durable divergence | A `restore_required` condition (gap, checksum failure, incompatible generation, or failed verification) that survives restart until a verified point is restored. |

## 5. Architecture

### 5.1 Components and data flow

```text
Active CP host (node1)                         Passive peer host (node2)
┌───────────────────────────────┐              ┌─────────────────────────────┐
│ chv-controlplane              │  mTLS agent  │ chv-agent                   │
│  SQLite writer (unchanged)    │  RPC/chunks  │  receiver + storage         │
│  snapshot scheduler/verifier  │─────────────►│  /var/lib/chv/control-plane-│
│  checkpoint-safe capture      │◄─────────────│  replication/<cluster_id>/  │
│  artifact manifest/encryption │ durable ack  │  opaque encrypted artifacts │
│  optional S3 PutObject        │              │  local status/journal file  │
│  BFF GET /v1/control-plane/sync              └─────────────────────────────┘
└───────────────────────────────┘
```

- **Passive peer is not a control-plane process.** Node2 runs `chv-agent`
  (with the existing ADR-029 node identity/credential) and a confined artifact
  store. It never starts a writable SQLite database from received artifacts,
  never serves BFF/gRPC CP APIs, and never accepts mutations.
- **Remote operator restore** is offline on the promoted host using local
  artifact files (or an operator-copied artifact from node2/local/S3) and
  `chv-controlplane adopt --new-instance`, not a mutation against a running
  passive/active CP.
- **Periodic snapshot replication.** Every verified periodic snapshot bundle
  (15-minute baseline) is sent to the selected peer by default and requires a
  durable ack; S3 upload is an additional optional copy. When no peer exists,
  local verified snapshots still run and status is `local_only`.
- **Peer selection.** Explicit `peer_node_id` wins; otherwise the active CP
  deterministically selects the lowest `node_id` among enrolled, non-removed
  nodes with a served `agent_endpoint_generation` that is not the active CP
  host. No candidate → `local_only`; configured peer unavailable → `degraded`.
- **Storage paths (proposed).** Active/local verified snapshots under
  `/var/lib/chv/backups/control-plane/`; peer artifacts under
  `/var/lib/chv/control-plane-replication/<cluster_id>/`. Existing
  pre-migration backups remain under `/var/lib/chv/backups/` (last 10).
- **No shared filesystem.** SQLite files are never opened or copied on NFS;
  peer/host transfer is authenticated chunked gRPC over the existing agent
  mTLS listener (a new additive receiver service/RPC, not a second listener).

### 5.2 Snapshot capture

1. Scheduler default every 15 minutes with local retention 96 verified copies
   (plus existing pre-migration copies retained separately).
2. Use the SQLite online backup API or `VACUUM INTO` (not raw copy of a live
   `.db`/`-wal` pair); checkpoint/sidecar state must not be raced.
3. Verify the snapshot with `PRAGMA integrity_check`, compute SHA-256, build a
   manifest, write owner-only (`0600`) temp file, `fsync`, and atomically
   rename with directory `fsync`. A failed verification is deleted/quarantined
   and never advances RPO or overwrites the last good copy.
4. Assemble the bundle: database, `/etc/chv/encryption.key` (and optional
   `/etc/chv/encryption.env` pointer), configured CA/CP server/client
   certificate and key material for the active deployment (including both
   `/etc/chv/certs/` and `/etc/chv/pki/` layouts), and `cluster_identity`
   (DB record + `/etc/chv/cluster_id` when present).
5. The bundle does **not** include host-local `controlplane.toml` or
   agent-local `node-credential.json`; restore provides a valid config and
   reissues/uses agent credentials under the restored key. The JWT/session
   signing secret stays host-local and sessions may be invalidated by
   promotion.
6. Encrypt client-side before local peer/S3 copy using the key hierarchy in
   §5.4. Verify ciphertext digest and decryptability before publish.

### 5.3 Continuous stream and generations

1. A base snapshot starts generation `g`; committed SQLite changes after it
   are captured as commit-ordered stream artifacts with monotonic positions
   within `g`. Capture MUST NOT ship uncommitted/invalid WAL frames or race a
   checkpoint; it uses a checkpoint-safe WAL reader with retained segments or
   an equivalent commit-ordered change log produced in the same commit.
2. Changing `peer_node_id` to switch peers starts a new generation at a
   verified base snapshot on the new peer; the old peer is not silently
   reused. A schema migration, checkpoint/WAL recycling that would remove
   unshipped frames, or retention pressure likewise starts a new generation at
   a verified base snapshot. The active CP MUST retain every WAL/snapshot/stream artifact
   needed after the last durably acked peer position and MUST NOT delete
   unacknowledged material until a newer verified generation base is durably
   acked by the peer. If quota/backpressure prevents preserving unacknowledged
   material, a new generation starts only after a verified base snapshot is
   durably acked; otherwise fail closed to `restore_required` rather than skip
   or delete unacked frames.
3. Every stream artifact carries `generation`, `start_position`,
   `end_position`, `prev_position`, `prev_sha256`/chain digest, manifest, and
   checksums. The peer accepts only contiguous artifacts; a duplicate
   `artifact_id` with identical digest is idempotent, a different digest is a
   conflict.
4. A position is acknowledged only after durable peer storage per §5.5. The
   active CP persists acked `(generation, position)` and exposes it as the
   only truth for lag/status. Active local capture durability is unchanged
   from the existing SQLite configuration; capture occurs only after commit
   returns and never treats active WAL append as a peer ack.

### 5.4 Bundle/key hierarchy

- **Credential encryption key** (`/etc/chv/encryption.key`): existing 64-hex
  AES-256-GCM key for stored credentials, node-agent credentials, and tenant
  backup credentials; it is inside the encrypted snapshot bundle so a restored
  DB can decrypt its rows. It is never used to encrypt the bundle itself.
- **Bundle recovery key**: separate 32-byte key, 64 hex chars, mode `0600`,
  provisioned separately from the bundle and never uploaded to S3 or logged.
  The normative custody default is operator/offline custody plus the active
  host's runtime copy at `recovery_key_file`; the passive peer MUST NOT hold a
  copy by default. A passive-peer copy is permitted only as an explicit
  operator opt-in profile with documented compensating controls (sealed
  storage/HSM and separated access), because key plus ciphertext on one host
  defeats the threat model. The key wraps a random per-bundle 256-bit
  data-encryption key (DEK) with authenticated encryption; the DEK encrypts
  chunked payload with AES-256-GCM. Lost recovery key means the bundle is
  unrecoverable.
- **Tenant per-cluster backup key** (ADR-036): remains distinct and, if
  stored in the CP DB, is protected by the restored DB/credential key when the
  CP bundle is opened; it does not become the bundle key. Agent-local
  `node-credential.json` files are not copied into the bundle.
- S3 must never receive plaintext key material; S3/HTTP requires TLS (D-CL7).
  Server-side encryption is optional defense in depth, not a replacement for
  client-side encryption.

### 5.5 Durable acknowledgement and retention

- Peer receives chunks into a temp file confined to the peer artifact root,
  enforces configured byte quota, verifies framing/size/SHA-256, checks
  generation/position continuity, `fsync`s the file, atomically renames it
  into place, and `fsync`s the directory. Only then returns ack with
  `artifact_id`, `generation`, `end_position`, and stored digest.
- Ack loss is retried; idempotent duplicate returns the same durable ack.
  Temp/partial files are never listed as valid artifacts and are quarantined
  or deleted on failure.
- Active CP retention retains every WAL/snapshot/stream artifact needed to
  resume after the last durably acked peer position and NEVER deletes
  unacknowledged material until a newer verified generation base is durably
  acked. Peer retention deletes only artifacts older than configured retention
  and never the newest verified snapshot/generation. Under quota pressure that
  cannot preserve unacknowledged material, start a new generation only after a
  verified base snapshot is durably acked; otherwise fail closed to
  `restore_required`.
- S3 uploads verified encrypted snapshot bundles with `PutObject`, using
  path-style option for S3-compatible endpoints such as RustFS. Optional S3
  failures do not fail peer/local replication while `required = false`; they
  surface in the separate S3 state/metrics and a separate S3-degraded alert.
  With `required = true` the backup run fails with `CP_S3_REQUIRED_FAILED` and
  raises a separate S3 alert.

## 6. State machines

### 6.1 Replication status state

```text
disabled/local_only ──peer configured & verified──► syncing
syncing ──durable ack at current committed position & fresh──► in_sync
in_sync ──new commit / snapshot in flight──► syncing
syncing|in_sync ──peer error / backlog / retention pressure──► degraded
degraded ──backlog cleared + durable ack──► syncing ──► in_sync
any ──gap / checksum failure / incompatible generation──► restore_required
restore_required ──verified restore/new generation acked──► syncing
```

Rules:

- `in_sync` requires durable ack of the active generation's current committed
  capture position within `in_sync_max_age_seconds` (default 30 s), no open
  error, and no pending/unacked commit. A socket connection or upload attempt
  is never enough. A CP restart resets status to `syncing` until a fresh ack.
  While idle, the CP probes the current committed position over the receiver
  channel at least every `in_sync_max_age_seconds / 3`; a matching durable
  probe ack refreshes `last_verified_ack_at` and keeps `in_sync` truthful.
  `chv_cp_replication_peer_ack_age_seconds` measures age since the last durable
  ack (artifact or probe) of the current committed position; exceeding the
  threshold transitions to `degraded`.
- `degraded` reports last acked position/age and `last_error`; it does not
  silently switch to a different peer.
- `restore_required` is persisted in the DB and not auto-cleared by reconnect;
  only a verified new base/generation or operator restore clears it.
- S3 state is a separate object (`disabled|pending|in_sync|degraded|required_failed`)
  and never changes the peer replication state.
- `local_only` when the top-level feature is enabled and no eligible second
  host exists; local verified snapshots run. `disabled` when the top-level
  feature gate is off; no replication or local snapshot schedule exists.

### 6.2 Generation lifecycle

```text
snapshotting -> verifying -> published_local -> uploading_peer -> peer_acked
                                                   └─ optional_s3_upload
peer_acked ──stream active──► streaming ──checkpoint/migration/retention──► new generation snapshot
```

A failed verification/upload aborts that attempt and leaves the previous
acked generation/retention point intact; it never marks the failed artifact
verified.

### 6.3 Restore/promotion sequence

```text
active running
  -> operator confirms old CP stopped/fenced (recorded)
  -> select newest contiguous verified point (peer stream > snapshot)
  -> verify manifest/checksums/decrypt/PRAGMA integrity_check
  -> restore DB + encryption.key + certs/CA + cluster_id
  -> chv-controlplane adopt --new-instance
       (journal promotion_id, increment cluster_epoch, mint cp_instance_id)
  -> emit + distribute operator-signed agent trust update
  -> start CP -> Recovering -> Ready -> verify agents converge, no VM recreation
```

Any verification failure stops before writing active paths. A copied DB must
not serve before epoch/trust promotion; agents reject lower epochs and fail
closed on equal-epoch/different-instance ambiguity (ADR-030 D-CL5).

## 7. API and proto surface

### 7.1 Read-only status API (BFF)

`GET /v1/control-plane/sync` (viewer-authenticated, read-only, HTTP 200 for all
typed states, including `degraded`/`restore_required`). Response shape is owned
by the contract; fields include `state`, `peer`, local generation/position,
`last_verified_ack_at`, lag/age, `last_error`, `restore`, and separate `s3`.
The browser never reads SQLite and never infers `in_sync` locally.

`/v1/health` stays compatible; replication status is exposed separately or as
an additive non-secret summary and does not silently redefine existing health
semantics. A passive receiver host is not a serving CP and returns no CP API
readiness.

### 7.2 Agent-side replication RPC

Add an additive service/RPC on the existing CP→agent mTLS listener (in
`proto/controlplane/control-plane-node.proto` or a new proto file bound to the
same listener; generated Rust only via `cargo build --workspace`):

- `PutControlPlaneArtifact(client-stream chunks) → ControlPlaneArtifactAck`
- `ListControlPlaneArtifacts` (authenticated active CP/admin)
- `ReadControlPlaneArtifact(server-stream)` (for operator restore/copy)
- `PruneControlPlaneArtifacts` (authenticated active CP only)
- `ProbeControlPlanePosition` (active CP sends current committed
  `(generation, position)`; peer verifies durable contiguous coverage and
  returns a fresh durable ack without writing artifact bytes; idle heartbeat)

Metadata in first chunk: `cluster_id`, `artifact_id`, `kind`, `generation`,
start/end/prev position, `sha256_ciphertext`, sizes, manifest digest. The agent
verifies the active CP client identity plus per-node credential; no new host
credentials or listener. TLS/auth errors fail closed; no plaintext HTTP.

### 7.3 Offline CLI

- `chvctl sync status` — human/JSON view of `GET /v1/control-plane/sync`.
- `chv-controlplane adopt --new-instance --config <path> --from-bundle
  <path> --recovery-key-file <path> --fence-confirmed --trust-update-out <path>`
  — offline restore/promotion implementation required by E14 (the command is
  referenced by prior docs but does not exist yet). `<path>` is a verified
  snapshot bundle or a recovery input directory/artifact set with a base
  bundle plus any newer contiguous peer stream segments; verification selects
  the newest contiguous verified point before touching active paths. It emits
  the canonical trust payload; the operator signs it offline with the pinned
  Ed25519 trust key. Proposed companion commands:
  `chvctl trust sign --key-file <path> --in <payload> --out <signed>`,
  `chv-agent trust apply --file <signed> --ack-out <path>`, and
  `chv-controlplane adopt --record-trust-acks --config <path> --ack-dir <dir>`.
  The canonical trust payload schema is owned by
  [`chv-control-plane-replication-v1`](../contracts/chv-control-plane-replication-v1.md)
  §9.2: `schema_version`, `cluster_id`, `previous_epoch`, `new_epoch`,
  `new_cp_instance_id`, `promotion_id`, `created_at`, and digest.
  An agent verifies signature/`cluster_id`/epoch monotonicity, atomically
  persists the updated `trusted_cp_instances` + minimum epoch with `fsync`,
  and returns a durable node-signed ack. Every enrolled, non-removed agent must
  ack before the new CP serves (`CP_PROMOTION_TRUST_INCOMPLETE`); offline
  agents must apply locally/offline and ack or already be tombstoned/removed.
- `chv-controlplane snapshot verify --bundle <path> --recovery-key-file <path>`
  — verification only, no active path change (proposed helper).

## 8. Data model

Proposed additive tables (separate from `backup_jobs`, `backup_schedules`,
`backup_history`; next migration number at implementation is 0103 as of
2026-12-18):

- `cp_replication_state` (singleton): `cluster_id`, `enabled`, `peer_node_id`,
  `generation`, `committed_position`, `acked_generation`, `acked_position`,
  `acked_at`, `state`, `restore_required_reason`, `last_error_code`,
  `last_error_at`, `updated_at`.
- `cp_replication_artifacts`: `artifact_id` primary key, `kind`
  (`snapshot_bundle|stream_segment`), `generation`, `start_position`,
  `end_position`, `prev_position`, `prev_sha256`, `sha256_ciphertext`,
  `size_bytes`, `schema_version`, `created_at`, `verified_at`,
  `peer_acked_at`, `s3_uploaded_at`, `retention_until`, `state`.
- `cp_snapshot_bundles`: `bundle_id`, `snapshot_id`, `created_at`,
  `sqlite_sha256`, `schema_version`, `manifest_json`, `local_path`,
  `verified_at`, `retention_until`.
- `cp_promotion_journal`: `promotion_id`, `base_epoch`, `target_epoch`,
  `new_cp_instance_id`, `bundle_digest`, `fence_confirmation`,
  `trust_update_digest`, `trust_acks_json`, `state`, `audit_id`, `started_at`,
  `completed_at` — makes `adopt --new-instance` crash-safe/idempotent.

`cluster_identity` (`cluster_id`, `cluster_epoch`, `cp_instance_id`,
`cp_boot_id`, timestamps) and agent `trusted_cp_instances` are prerequisites
defined by ADR-030/D-CL5 and are not yet implemented; E14 must land them
before any fenced promotion claim. The synthetic WebUI `c-fleet-1` is not an
authority.

## 9. Failure modes

| Failure | Behavior |
|---|---|
| Active CP crash/restart | Restart status `syncing`; resume capture from last verified generation/position; no stale `in_sync`. Workloads continue; management mutations unavailable. |
| Peer host unreachable | `degraded` with `CP_REPLICATION_PEER_UNAVAILABLE`; bounded retry; local snapshots continue; retention prevents silent gap; never report off-host copy current. |
| Peer agent old/unsupported RPC | `degraded` with `CP_REPLICATION_UNSUPPORTED` (HTTP `FailedPrecondition`/409; gRPC `UNIMPLEMENTED`); do not fall back to unauth copy. |
| Backlog exceeds retention | Start new verified base generation only after snapshot verified/acked; if not possible, `restore_required`; never skip sequence. |
| Checksum/gap/generation mismatch | Fail closed to `restore_required`, quarantine artifact, never overwrite last good copy. |
| Disk full on peer | `CP_REPLICATION_CAPACITY_EXHAUSTED`; partial temp deleted/quarantined; degraded; no false ack. |
| S3 down (optional) | Separate S3 degraded state; peer/local unaffected; backup run continues. |
| S3 down (`required=true`) | Backup run fails with `CP_S3_REQUIRED_FAILED`; alert; format unchanged. |
| Missing/mismatched `/etc/chv/encryption.key` | Restore verification fails closed (`CP_RESTORE_KEY_MISSING`); DB restore without key is not success. |
| Lost recovery key | Bundles unrecoverable; documented; no plaintext fallback. |
| Restore integrity/key/identity mismatch | Refuse before touching active DB; preserve current files; record audit. |
| Two CPs / copied DB | Passive never serves; promotion increments epoch/new instance; agents reject lower/ambiguous epoch; operator stop/fence mandatory. |
| Schema/binary mismatch | Restore requires matching/compatible DB schema and binary; forward-only migration rollback is restore-from-backup. |

## 10. Security

- Reuse ADR-029 mTLS node identity and per-node credential; bind receiver to
  the active CP client identity; no SSH/rsync/new host credentials.
- Client-side authenticated encryption of every artifact before it leaves the
  active host; separate recovery key from the bundled credential key; owner-only
  files (`0600`), symlink rejection, confined peer root, byte quota.
- Status API is viewer read-only and exposes no secrets/artifact bytes; restore
  CLI is root/admin, explicit `--fence-confirmed`, audited with operator
  identity, bundle digest, base/target epoch, and resulting instance id.
- Logs/audit/metrics never include keys, plaintext manifests with secrets,
  credentials, or artifact contents. Certificate revocation is not a
  data-plane fence.
- High-risk change disclosure applies (lifecycle authority, mTLS/authz,
  database migrations, data loss); PRs link verification evidence.

## 11. Observability

Emit canonical D-CL12 names only (no parallel spellings):

| Metric | Type | Labels |
|---|---|---|
| `chv_cp_replication_state` | gauge (one-hot) | `state` (`disabled|local_only|syncing|in_sync|degraded|restore_required`) |
| `chv_cp_replication_lag_seconds` | gauge | none |
| `chv_cp_replication_peer_ack_age_seconds` | gauge | none |
| `chv_cp_replication_failures_total` | counter | `reason` |
| `chv_cp_snapshot_last_verified_timestamp_seconds` | gauge | none |
| `chv_cp_snapshot_failures_total` | counter | `reason` |
| `chv_cp_s3_state` | gauge (one-hot) | `state` (`disabled|pending|in_sync|degraded|required_failed`) |
| `chv_cp_s3_last_success_timestamp_seconds` | gauge | none |

Audit events: snapshot verified, peer ack advanced, generation changed,
gap/checksum failure, retention deletion, S3 upload success/failure,
promotion/restore start/refuse/complete, trust update. Alerts: `degraded` state
(including peer unavailable, ack age/lag over threshold, retention pressure, or
unsupported receiver), `restore_required`, missing/stale verified snapshot,
separate S3 `degraded` state, and required S3 failure. No fabricated zero before
the emitter lands (E06 rule).

## 12. Performance and SLO (design targets, not claims)

| Objective | Design target | Measurement |
|---|---|---|
| Management-plane RPO (peer, normal operation) | committed position acked within lag target; no lost acknowledged point | measure acked `(generation, position)` vs committed position and deliberate CP crash |
| Snapshot RPO (local/peer; optional S3 when enabled) | ≤ 15 min cadence; retention 96 | age of newest verified bundle at loss |
| Management-plane RTO | ≤ 60 min for 5 nodes (manual stop/fence + restore/promote + agent convergence) | timed drill |
| Peer replication lag | p95 ≤ 30 s under normal load (target) | `chv_cp_replication_lag_seconds` / ack age |
| Peer overhead | bounded WAL/disk retention and chunked streaming; no unbounded memory | soak/backpressure evidence |

Running VMs are unaffected and not part of management RTO. No scale claim beyond
existing cluster qualification targets until E14/E13 evidence exists.

## 13. Rollback

- Restore an older verified snapshot/bundle with matching recovery key,
  credential key, certs/CA, cluster identity, and schema-compatible binary;
  promotion increments epoch and mints a new instance id.
- Schema migrations are forward-only; an older binary requires its matching
  restored DB. Never hand-edit live DB/WAL/SHM files; stop CP and remove stale
  sidecars only as part of the restore procedure.
- Disable `[control_plane_replication]` and/or S3 upload to stop new
  replication without deleting verified artifacts; UI must show `disabled`
  (or `local_only` only when the gate stays enabled with no peer), never stale
  `in_sync`.
- Roll back the feature itself by reverting the binary and leaving stored
  artifacts for operator inspection/retention; no automatic deletion.

## 14. Qualification

Evidence under `docs/evidence/cluster-1.0/E14-control-plane-replication.md`.
Gates: local-only; deterministic peer selection; snapshot bundle integrity;
continuous commit-ordered replication; crash/checkpoint/schema restart;
peer offline/backpressure/retention; split-brain refusal; restore/promotion
with key/CA/identity/epoch and signed trust acks; RustFS S3
optional/required; WebUI truthfulness (all five enabled states plus
`disabled`); CP-outage VM/network continuity; exact evidence record.
See ADR-051 Qualification gates for the normative list.

## 15. Open questions

1. The exact checkpoint-safe WAL capture implementation boundary (SQLite WAL
   reader with retained segments vs. transaction-ordered change log) must be
   chosen and crash-tested in E14; the invariants here are fixed.
2. Default peer artifact byte quota and retention age/count beyond the newest
   verified snapshot are deployment defaults to confirm during E14.
3. Whether S3 becomes `required = true` by default after a future qualification
   gate, and the migration path for existing configs, is deferred.
4. Default recovery-key custody is operator/offline plus the active host's
   runtime copy; passive-peer storage is an explicit opt-in profile requiring
   documented compensating controls and remains deferred. The key must never
   be inside the bundle or S3.
5. Should a dedicated CP-only host without an enrolled node agent be supported
   as a passive peer later, or is requiring the existing node agent sufficient
   for v1? v1 requires an enrolled node agent.
6. Should `chv-controlplane adopt --new-instance` also expose a read-only
   `plan` subcommand for dry-run verification? Recommended for operator
   clarity, not required for the first slice.
