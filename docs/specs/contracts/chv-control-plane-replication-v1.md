# CHV Control-Plane Replication v1

**Status:** Proposed — 2026-12-18
**Consumers:** `chv-controlplane-service`, `chv-controlplane-store`, `chv-agent` (passive receiver), `chv-webui-bff`, `chvctl`, operators, qualification scripts
**Authority:** [ADR-051](../adr/051-active-passive-control-plane-replication.md), amending [ADR-011](../adr/011-single-node-controlplane.md) and [ADR-030](../adr/030-cluster-topology-and-control-plane-availability.md), with peer transport by [ADR-029](../adr/029-multi-host-dispatch.md). Tenant VM/volume backup remains [ADR-036](../adr/036-backup-and-restore-architecture.md)/[`chv-backup-restore-v1`](chv-backup-restore-v1.md).

## 1. Purpose and scope

This contract defines active-passive replication of the control-plane SQLite
database to a passive peer node, verified snapshot bundles, optional
S3-compatible upload, fenced restore/promotion, and the read-only sync status
surface used by the WebUI, `chvctl`, metrics, and qualification harnesses.

In scope:

- replication role/state and deterministic peer selection;
- generation/position stream artifacts and durable peer acknowledgement;
- verified snapshot bundle manifest, key hierarchy, and retention;
- optional S3 target configuration/status and later `required` mode;
- restore/promotion CLI and trust-update artifact;
- agent-side passive receiver RPC on the existing mTLS listener;
- read-only status API and typed error codes.

Out of scope:

- automatic failover, leader election, quorum promotion, or a second active
  control plane (ADR-051);
- active-active/multi-writer SQLite, SQLite on shared NFS, or a consensus
  database;
- host VM HA-lite/BMC fencing/automatic VM restart (superseded ADR-034/E12);
- tenant VM/volume backup/restore (`chv-backup-restore-v1`, E11), tenant
  `backup_jobs`/`backup_schedules` tables, or `/v1/backups/**` routes;
- guest application consistency, cross-cluster/multi-site DR, or zero RPO/RTO.

**Current state:** design-only. No replication coordinator, passive receiver,
snapshot bundle, S3 upload, adoption command, or sync status endpoint exists in
the tree. The tenant backup fence (`501 NOT_IMPLEMENTED`) remains unchanged.

## 2. Normative terms

The key words **MUST**, **MUST NOT**, **SHOULD**, and **MAY** are normative.

| Term | Meaning |
|---|---|
| Active control plane | Single `chv-controlplane` process that owns the SQLite writer and serves API/gRPC. |
| Passive peer | Enrolled node with an agent receiver storing encrypted replication artifacts; never a serving control plane and never a SQLite writer. |
| Generation | Monotonic integer started by a verified base snapshot, especially at schema migration or WAL retention boundary. |
| Position | Monotonic commit-ordered capture position within a generation. `(generation, position)` names a replicated state. |
| Artifact | Immutable encrypted snapshot bundle or stream segment with manifest and digest. |
| Durable ack | Peer acknowledgement after receipt, checksum/framing verification, temp write, `fsync`, atomic rename, and directory `fsync`. |
| Snapshot bundle | Encrypted archive of SQLite snapshot, `/etc/chv/encryption.key`, configured CA/CP certificate/key material, and `cluster_identity`. |
| Recovery key | Separate 32-byte key in operator/offline custody plus the active host's runtime copy by default; no passive-peer copy by default (explicit operator opt-in only); never inside the bundle or in S3. |
| Promotion | Offline, explicitly fenced restore that increments `cluster_epoch` and mints a new `cp_instance_id` before serving. |
| Membership quorum | D-CL4 voter set for cluster/VM decisions; **not** a replication or promotion quorum. |

## 3. Configuration and feature gate

Proposed typed config, disabled by default and refused under legacy authority
mode by the same fail-closed validation style as existing cluster gates:

```toml
[control_plane_replication]
enabled = false
peer_node_id = ""                  # optional explicit override
snapshot_interval_seconds = 900    # 15 minutes
local_retention_count = 96
in_sync_max_age_seconds = 30
peer_storage_path = "/var/lib/chv/control-plane-replication"
recovery_key_file = "/etc/chv/backup-recovery.key"

[control_plane_replication.s3]
enabled = false
required = false                   # reserved switch; format unchanged
endpoint = "https://s3.example.invalid"
bucket = "chv-control-plane"
prefix = ""
region = "us-east-1"
path_style = true                  # RustFS/S3-compatible support
credential_ref = "secret://control-plane/s3"
```

Rules:

- `enabled = false` MUST make no replication claim; status is `disabled`.
  There is no independent local snapshot schedule; `local_only` requires the
  top-level `enabled = true` with no eligible peer.
- `s3.enabled = true` requires top-level `enabled = true`; otherwise
  `InvalidArgument` (no hidden S3-only worker).
- `s3.required = true` requires `s3.enabled = true`; otherwise
  `InvalidArgument`.
- Replication MUST NOT reuse `[ha]` or `[backup]`. S3 MUST require TLS; plain
  HTTP endpoints are refused (D-CL7), unlike the legacy delete-only tenant
  shipper which accepts HTTP and MUST NOT be reused as-is for uploads.
- `peer_storage_path` MUST be absolute, outside runtime/tmp paths, owned by the
  receiver service user, and confined for every artifact operation. Symlinks
  are refused.
- Next free control-plane migration when implementing is `0103`.

## 4. Roles, peer selection, and state

### 4.1 Role

The control-plane database is always the active writer in the serving process.
The passive role is a node-agent function, not a second control-plane process.
A serving process MUST refuse to start if configured as a passive role or if
its `cluster_identity` conflicts with a reachable live epoch (ADR-030 D-CL5).

### 4.2 Peer selection

Peer selection applies when the feature gate is enabled. When enabled, an
eligible second host is the default peer with no S3 or operator copy required.

1. If `peer_node_id` is non-empty, it MUST be selected or the state MUST be
   `degraded`; active code MUST NOT silently fail over to another peer.
2. Otherwise eligible peers are enrolled, non-removed nodes with a served
   `agent_endpoint_generation` that are not the active CP host; the lowest
   `node_id` ascending is selected deterministically.
3. If no eligible peer exists, state is `local_only`.
4. Peer endpoints use the existing ADR-029 per-node mTLS identity/credential;
   no SSH, rsync, shared NFS SQLite, or second listener is permitted.

### 4.3 Replication state machine

| State | Required condition |
|---|---|
| `disabled` | Top-level feature gate off; no replication or local snapshot schedule. |
| `local_only` | Top-level feature enabled and no eligible second host; local verified snapshots run. |
| `syncing` | Feature enabled and peer selected/starting, or stream/snapshot in flight, and current committed position not yet durably acked. |
| `in_sync` | Peer durably acked the active generation's current committed position within `in_sync_max_age_seconds`, with no open error or unacked commit. Socket/queue/upload state is insufficient. |
| `degraded` | Configured peer unavailable/erroring, ack stale beyond threshold, backlog growing, retention pressure, or receiver unsupported. |
| `restore_required` | Gap, checksum/framing failure, incompatible generation, or failed verification; persists across restart until verified restore/new generation ack. |

A CP restart MUST reset observable state to `syncing` until a fresh durable ack
arrives; it MUST NOT retain a stale `in_sync`. S3 state is independent
(`disabled|pending|in_sync|degraded|required_failed`) and MUST NOT change the
peer state.

## 5. Snapshot bundle contract

### 5.1 Manifest (version 1)

```json
{
  "manifest_version": 1,
  "bundle_id": "cpb-<ulid>",
  "cluster_id": "cl-...",
  "created_at": "2026-12-18T10:00:00Z",
  "schema_version": "0102",
  "generation": 4,
  "position": "0000000000000100/00000042",
  "snapshot": {
    "sqlite_sha256": "hex",
    "sqlite_size_bytes": 123456,
    "integrity_check": "ok"
  },
  "objects": [
    {"name": "controlplane.db", "sha256": "hex", "size_bytes": 123456},
    {"name": "encryption.key", "sha256": "hex", "size_bytes": 64},
    {"name": "pki/ca.crt", "sha256": "hex", "size_bytes": 1024},
    {"name": "cluster_identity", "sha256": "hex", "size_bytes": 32}
  ],
  "encryption": {
    "algorithm": "aes-256-gcm",
    "chunk_size": 1048576,
    "wrapped_dek": "base64",
    "kdf": "none-random-dek"
  }
}
```

The `schema_version` value `0102` above is illustrative of the pre-E14
database schema; the E14 implementation updates this example to the migration
it actually applies (proposed as `0103` in §3).

Field rules:

- Manifests and logs MUST NOT contain plaintext key material or credential
  contents; hashes/sizes only.
- Required objects: `controlplane.db`, `encryption.key`, configured CA/CP
  server, client, and node CA certificate/key material (covers
  `/etc/chv/certs/` and `/etc/chv/pki/` layouts), and `cluster_identity` (DB
  record + optional `/etc/chv/cluster_id` file when present). Missing required
  material fails verification.
- Bundle MUST NOT include host-local `controlplane.toml`, JWT/session secrets,
  or agent-local `node-credential.json`.
- SQLite snapshot MUST be produced with SQLite online backup/VACUUM INTO and
  verified with `PRAGMA integrity_check`; raw copy of a live `.db`/`-wal` pair
  is forbidden.
- Authors MUST write temp, `fsync`, verify, atomically rename, and directory
  `fsync` with owner-only (`0600`) permissions.

### 5.2 Key hierarchy

1. `/etc/chv/encryption.key` (credential encryption key) is inside the bundle
   because restored DB credentials cannot decrypt without it. It MUST NOT
   encrypt the bundle itself.
2. A separate `recovery_key_file` (32 random bytes, encoded as 64 hex chars,
   `0600`) unwraps a random per-bundle 256-bit DEK; payload chunks use
   AES-256-GCM with per-chunk nonces. The recovery key MUST NOT be inside the
   bundle or uploaded to S3; loss makes the bundle unrecoverable. The
   normative custody default is operator/offline custody plus the active
   host's runtime copy; the passive peer MUST NOT hold a copy by default. A
   passive-peer copy is allowed only as an explicit operator opt-in profile
   with documented compensating controls (sealed storage/HSM, separated
   access) and MUST NOT be the default.
3. The restored DB/key/certs MUST verify before any active path is touched.

## 6. Continuous stream contract

Each stream segment manifest includes `artifact_id`, `cluster_id`, `generation`,
`start_position`, `end_position`, `prev_position`, `prev_sha256`,
`sha256_ciphertext`, `size_bytes`, `schema_version`, `created_at`.

- Segments MUST be contiguous and conflict-free: same `artifact_id` with the
  same digest is idempotent; a different digest is `CP_REPLICATION_CONFLICT`.
- Changing `peer_node_id` to switch peers starts a new generation on the new
  peer only after a verified base snapshot is durably acked there. A schema
  migration, checkpoint/WAL recycling of unshipped frames, or retention
  pressure likewise starts a new generation only after a verified base
  snapshot is durably acked.
- Active retention MUST retain every WAL/snapshot/stream artifact needed to
  resume after the last durably acked peer position and MUST NOT delete
  unacknowledged material until a newer verified generation base is durably
  acked by the peer.
- If quota/backpressure prevents preserving unacknowledged material, a new
  generation may start only after a verified base snapshot is durably acked;
  otherwise fail closed to `restore_required` rather than delete or skip
  unacked frames.
- Capture MUST be checkpoint-safe (retained WAL segments or equivalent
  commit-ordered change log). Stream frames are captured after commit and do
  not alter active SQLite durability semantics.

## 7. Agent receiver RPC and durable acknowledgement

Additive service on the existing ADR-029 CP→agent mTLS listener (in
`proto/controlplane/control-plane-node.proto` or a new proto file; generated
Rust only via `cargo build --workspace`; additive per ADR-014):

| RPC | Direction | Semantics |
|---|---|---|
| `PutControlPlaneArtifact` | CP client-stream → agent | First chunk carries artifact metadata/manifest digest; subsequent chunks carry ciphertext. Agent verifies CP client identity + per-node credential, confines path, enforces quota, verifies size/SHA-256/framing/generation continuity, fsyncs file, atomically renames, fsyncs directory, then returns ack with `artifact_id`, `generation`, `end_position`, `sha256_ciphertext`, `durable_at`. |
| `ListControlPlaneArtifacts` | CP unary | Authenticated active CP lists committed artifacts with metadata; never includes partial temp files. |
| `ReadControlPlaneArtifact` | CP server-stream | Authenticated active CP/operator restore path reads committed ciphertext; peer never decrypts. |
| `PruneControlPlaneArtifacts` | CP unary | Active CP deletes only artifacts older than retention and never the newest verified snapshot/generation. |
| `ProbeControlPlanePosition` | CP unary | CP sends its current committed `(generation, position)` and peer verifies its durable store contains contiguous artifacts through that point, returning a fresh durable ack without writing artifact bytes. Used for idle heartbeat/freshness. |

- Ack MUST NOT be returned on bytes received, connection open, or unverified
  temp write. Losing an ack triggers idempotent retry; duplicate bytes return
  the same ack. Partial files are quarantined/deleted and never listed.
- While idle with no new commits, the CP probes the current committed
  position at least every `in_sync_max_age_seconds / 3` (default 10 s). A
  matching durable probe ack refreshes `peer.last_verified_ack_at`;
  `chv_cp_replication_peer_ack_age_seconds` measures age since the last
  durable ack of the current committed position (artifact or probe), and
  `in_sync` degrades to `degraded` when that age exceeds the threshold.
- A passive peer MUST NOT open received artifacts as a writable SQLite DB, run
  control-plane workers, serve BFF/gRPC CP endpoints, dispatch agent work, or
  accept mutations. Materialization for verification, if supported, is
  read-only.
- The peer writes a local status/journal file for triage when the active CP is
  unavailable; the WebUI is served only by the active CP.

## 8. Optional S3 target

- Every verified periodic snapshot bundle is replicated to the selected peer
  by default through the agent receiver and requires a durable ack; S3 is an
  additional copy, not a prerequisite.
- Uploads only verified, client-side-encrypted snapshot bundles with
  `PutObject` to the configured prefix (`<prefix><cluster_id>/<bundle_id>/`),
  using TLS and the configured credential source. The recovery key and
  plaintext payload MUST NOT leave the active host.
- `required = false`: S3 failures set only `s3.state = degraded`, surface in
  separate S3 metrics and a separate S3-degraded alert, and do not fail
  local/peer replication or change replication state.
- `required = true`: S3 failure fails the backup run with
  `CP_S3_REQUIRED_FAILED` and raises an S3 alert; artifact format and worker
  flow are unchanged.
- RustFS is the reference S3-compatible qualification endpoint; implementations
  MUST work with path-style addressing and MUST NOT depend on AWS-only
  features.

## 9. Status API and CLI

### 9.1 Read-only status

`GET /v1/control-plane/sync` on the viewer-authenticated BFF router returns
HTTP 200 with a typed state (including `degraded`/`restore_required`):

```json
{
  "role": "active",
  "state": "in_sync",
  "peer": {
    "present": true,
    "node_id": "node2",
    "hostname": "node2",
    "endpoint": "https://node2:9443",
    "last_contact_at": "2026-12-18T10:00:00Z",
    "last_verified_ack_at": "2026-12-18T09:59:58Z",
    "acked_generation": 4,
    "acked_position": "0000000000000100/00000042",
    "committed_generation": 4,
    "committed_position": "0000000000000100/00000042",
    "lag_seconds": 1,
    "lag_bytes": 4096
  },
  "last_error": null,
  "restore": {"required": false, "reason": null, "expected_generation": null, "expected_position": null},
  "s3": {"configured": false, "state": "disabled", "last_success_at": null, "last_error": null},
  "generated_at": "2026-12-18T10:00:00Z"
}
```

- `peer` fields are nullable/no peer when `local_only`/`disabled`.
- Browser MUST NOT read SQLite and MUST NOT infer `in_sync` from API call
  success, socket state, or upload attempts; it renders the server state
  verbatim and shows last error/lag/peer context.
- S3 is always a separate object; optional S3 failure MUST NOT make the peer
  indicator look degraded. `/v1/health` remains backwards-compatible and may
  add only a non-secret additive replication summary; cluster health semantics
  are not silently redefined.

### 9.2 Offline CLI and restore

- `chvctl sync status` reads `GET /v1/control-plane/sync` (human/JSON).
- `chv-controlplane adopt --new-instance --config <path> --from-bundle <path>
  --recovery-key-file <path> --fence-confirmed --trust-update-out <path>`
  (E14 deliverable; does not exist today) performs offline restore + fenced
  promotion:
  1. requires an explicit operator fence confirmation (`--fence-confirmed`) for
     the stopped/network-fenced old active host and records it in audit/journal.
     The recovery input path may be a standalone verified snapshot bundle or a
     directory/artifact set containing a base bundle plus contiguous peer
     stream segments; verification selects the newest contiguous verified
     point.
  2. selects newest contiguous verified point (peer stream if newer than
     snapshot), verifies manifest/checksums/decryptability and
     `PRAGMA integrity_check` before touching active paths;
  3. restores DB, matching `/etc/chv/encryption.key`, configured certs/CA, and
     `cluster_identity`; removes stale `-wal`/`-shm` sidecars only as part of
     staged replacement; preserves current files on failure;
  4. journals promotion, increments `cluster_epoch`, mints new `cp_instance_id`,
     and writes a canonical trust-update payload for all agents;
  5. the operator signs the payload with the offline-held Ed25519 operator
     trust key (public key pinned on each agent at enrollment; private key
     never stored in CP DB, bundle, S3, or passive peer);
  6. each agent verifies signature/`cluster_id`/epoch monotonicity, atomically
     persists the updated `trusted_cp_instances` and minimum accepted epoch
     with `fsync`, and emits a durable node-signed ack with artifact digest
     and `promotion_id`; the new CP records acks from every enrolled,
     non-removed agent before serving (`CP_PROMOTION_TRUST_INCOMPLETE`
     otherwise);
  7. starts only after all trust acknowledgements are recorded; agents refuse
     lower epochs and fail closed on equal epoch with different instance id.
- Proposed trust CLI surfaces (E14 deliverables): `chvctl trust sign
  --key-file <path> --in <payload> --out <signed>`, `chv-agent trust apply
  --file <signed> --ack-out <path>`, and `chv-controlplane adopt
  --record-trust-acks --config <path> --ack-dir <dir>`. The signed payload
  carries `schema_version`, `cluster_id`, `previous_epoch`, `new_epoch`,
  `new_cp_instance_id`, `promotion_id`, `created_at`, and digest; the ack
  carries the same digest/`promotion_id`, `node_id`, applied epoch/instance,
  and `applied_at`. Offline/unreachable agents block start until they apply
  the artifact locally/offline and ack, or are already tombstoned/removed in
  the restored DB; excluding a live node is refused.
- `chv-controlplane snapshot verify --bundle <path> --recovery-key-file <path>`
  is a proposed verification-only helper with no active-path mutation.

## 10. Data model

Proposed additive tables (separate from tenant backup tables):

- `cp_replication_state`: singleton status/acked position/error/restore flag as
  exposed in §9. The acknowledged position and persisted `restore_required`
  survive restart, but `in_sync` is never sticky: on CP restart the observable
  state resets to `syncing` until a fresh durable ack of the current committed
  position arrives.
- `cp_replication_artifacts`: immutable artifact metadata, generation/position,
  `prev_sha256`, digests, verified/peer-acked/S3 timestamps, retention.
- `cp_snapshot_bundles`: snapshot/bundle manifest, SQLite digest, local path,
  verification/retention.
- `cp_promotion_journal`: promotion idempotency record with base/target epoch,
  new instance id, fence confirmation, bundle digest, audit id, trust-update
  digest, per-agent trust acknowledgements, states.
- Prerequisites from ADR-030 D-CL5: `cluster_identity` and agent
  `trusted_cp_instances` (not implemented today and required before any
  promotion claim).

## 11. Errors and mapping

| Code | Condition | HTTP/gRPC mapping |
|---|---|---|
| `CP_REPLICATION_CONFLICT` | Same artifact id with different digest, or conflicting generation | `Conflict`/409, gRPC `ALREADY_EXISTS`/`CONFLICT` |
| `CP_REPLICATION_GAP` | Sequence/position gap or missing predecessor | `FailedPrecondition`/409, gRPC `FAILED_PRECONDITION` |
| `CP_REPLICATION_CHECKSUM_MISMATCH` | Size/framing/digest mismatch | `FailedPrecondition`/409, gRPC `DATA_LOSS` |
| `CP_REPLICATION_PEER_UNAVAILABLE` | Configured peer unreachable/revoked/no endpoint | `Unavailable`/503, gRPC `UNAVAILABLE` |
| `CP_REPLICATION_CAPACITY_EXHAUSTED` | Peer quota/disk full | `ResourceExhausted`/409, gRPC `RESOURCE_EXHAUSTED` |
| `CP_REPLICATION_UNSUPPORTED` | Peer agent lacks receiver/RPC version | `FailedPrecondition`/409, gRPC `UNIMPLEMENTED` |
| `CP_S3_REQUIRED_FAILED` | `required = true` S3 upload failure | `Unavailable`/503 |
| `CP_RESTORE_KEY_MISSING` | Missing/mismatched credential or recovery key | `AccessDenied`/403 |
| `CP_RESTORE_INTEGRITY_FAILED` | Manifest/checksum/decrypt/`integrity_check` failure | `FailedPrecondition`/409, gRPC `DATA_LOSS` |
| `CP_PROMOTION_FENCE_REQUIRED` | Restore requested without explicit fence confirmation | `FailedPrecondition`/409 |
| `CP_PROMOTION_EPOCH_CONFLICT` | Identity/epoch conflict or stale instance | `Conflict`/409 |
| `CP_PROMOTION_TRUST_INCOMPLETE` | Not every enrolled, non-removed agent durably acknowledged the signed trust update | `FailedPrecondition`/409 |

Errors fail closed; partial artifacts are never advertised as verified and
`restore_required` is never cleared by retry alone.

## 12. Metrics and alerts

Canonical names (owned by D-CL12/E06/E14; no parallel spellings):

| Metric | Type | Labels |
|---|---|---|
| `chv_cp_replication_state` | gauge (one-hot) | `state` = `disabled\|local_only\|syncing\|in_sync\|degraded\|restore_required` |
| `chv_cp_replication_lag_seconds` | gauge | none |
| `chv_cp_replication_peer_ack_age_seconds` | gauge | none |
| `chv_cp_replication_failures_total` | counter | `reason` |
| `chv_cp_snapshot_last_verified_timestamp_seconds` | gauge | none |
| `chv_cp_snapshot_failures_total` | counter | `reason` |
| `chv_cp_s3_state` | gauge (one-hot) | `state` = `disabled\|pending\|in_sync\|degraded\|required_failed` |
| `chv_cp_s3_last_success_timestamp_seconds` | gauge | none |

Alerts: `degraded` state (including peer unavailable, ack age/lag beyond
threshold, retention pressure, or unsupported receiver), `restore_required`,
missing/stale verified snapshot, separate S3 `degraded` state, and required S3
failure. Alerts and logs MUST NOT include keys, credentials, or artifact
contents; no fabricated zero series before emitters land.

## 13. Idempotency, compatibility, and tests

- Artifact ids are immutable; identical-byte retries are idempotent, digest
  conflicts fail closed. Promotion journals make restore retry safe.
- Feature gate defaults off; single-host installs remain unchanged. Peer
  version/schema compatibility requires the same replication manifest version
  and a schema-compatible restore binary; N-1 skew with a passive peer is
  refused or starts a fresh generation only when the peer advertises support.
- High-risk change disclosure and linked evidence are required for
  implementation PRs (lifecycle authority, mTLS/authz, migrations, data loss).
- Required tests: unit state derivation (all five enabled states plus
  `disabled`), durable ack loss/retry, conflict/gap/checksum, bundle missing
  key/wrong key/checksum, retention, peer selection
  deterministic/configured-peer-unavailable, checkpoint/schema-generation
  boundary, crash/restart status reset, idle probe freshness, S3
  optional/required with RustFS, restore/fenced promotion/split-brain refusal,
  signed trust-update apply/ack/offline-node block, BFF/CLI contract rows,
  WebUI indicator truthfulness, metrics golden/dictionary
  and alert rule checks.

## 14. Evidence

Qualification evidence belongs in
`docs/evidence/cluster-1.0/E14-control-plane-replication.md` and must satisfy
the gates in ADR-051 §Qualification gates. No capability claim is permitted
before that evidence is reviewed.
