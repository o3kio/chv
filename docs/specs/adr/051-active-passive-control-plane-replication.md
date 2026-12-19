# ADR-051 — Active-Passive Control-Plane SQLite Replication and Recovery

## Status

Proposed — 2026-12-18. Replacement HA direction for the `cluster-1.0` program.

Relationship to existing decisions:

- **Amends** [ADR-011](011-single-node-controlplane.md): the control plane
  remains a single active SQLite writer with no leader election, no consensus,
  and no multi-writer deployment. The former “no replication” clause is
  narrowed: one passive, non-serving replica on a second host is permitted so
  the active database survives host loss. The replica MUST NOT serve control
  plane requests or become active without an explicit fenced promotion.
- **Amends** [ADR-030](030-cluster-topology-and-control-plane-availability.md):
  replaces the “cold standby with operator-copied backup only” control-plane
  availability model with continuous active-passive SQLite replication plus
  periodically verified snapshots. ADR-030's cluster membership, identity,
  epoch, and agent-trust invariants remain in force.
- **Supersedes** [ADR-034](034-ha-fencing-and-failure-recovery.md) and the
  HA-lite host-failover direction (`ha-failover-spec.md`,
  `chv-ha-policy-v1.md`, E12) as CHV's proposed HA solution. CHV does not
  propose automatic restart of VMs from a failed host as part of this ADR.
  The volume-lease and ownership invariants used by live migration remain
  governed by ADR-031/ADR-033 and the canonical decisions; they are not
  changed by this supersession.
- **Distinct from** [ADR-036](036-backup-and-restore-architecture.md):
  ADR-036 covers tenant VM/volume backup and restore (E11). This ADR covers
  the control-plane SQLite database, its credential-encryption key,
  certificates, and cluster identity (E14). The two surfaces may share target
  primitives such as S3, but MUST NOT share the fenced tenant `backup_jobs`
  API or schema.
- **Depends on** [ADR-029](029-multi-host-dispatch.md) for the authenticated
  control-plane-to-agent channel used to reach the second host. No SSH,
  rsync, or new host credentials are introduced.
- **Preserves** [ADR-006](006-partition-policy.md): when the control plane is
  unavailable, running workloads and local networking continue; no node may
  self-promote to control plane.

Capability tier: **design-only**. No replication capture, peer receiver,
periodic snapshot scheduler, S3 upload, promotion command, or sync indicator
exists in the tree today. No HA or DR capability is claimed until the
qualification gates below pass.

## Context

### 1. Current state

The control plane is one process with one SQLite database in WAL mode
(`crates/chv-controlplane-store/src/db.rs`; ADR-011). It has:

- a pre-migration SQLite file copy under `/var/lib/chv/backups/` retaining the
  last 10 copies, created after a best-effort WAL checkpoint;
- manual operator backup/restore instructions in
  [`docs/OPERATIONS.md`](../../OPERATIONS.md) and
  [`docs/runbooks/control-plane-dr.md`](../../runbooks/control-plane-dr.md);
- no periodic verified control-plane snapshot scheduler;
- no off-host control-plane transport (`backup_shipper.rs` only implements
  retention delete for the fenced tenant backup subsystem);
- no `chv-controlplane adopt --new-instance` command, despite ADR-030 and the
  canonical decisions referencing it.

ADR-030 describes a cold-standby backup unit (DB + CA/CP certificates +
cluster identity), and the cluster control-plane spec §12.2 designs a
15-minute snapshot retaining 96 copies, but explicitly says CHV ships no
off-host transport. ADR-034/E12 separately propose HA-lite host fencing and VM
restart, which requires a quorum of at least three voters and a BMC fence and
does not protect the control-plane database.

The target deployment model is two hosts (node1 ↔ node2): the control plane
runs actively on one host, the second host is available as a passive SQLite
replica, running VMs and networking must survive a control-plane outage, HA is
not required for guest workloads, and automatic failure detection/failover is
out of scope. A verified active-passive SQLite replica is the availability
mechanism the product needs instead of a quorum-and-BMC host-failover stack.

### 2. Requirements

1. **Single active source.** The active control-plane SQLite database is the
   sole source of truth and the only writer. The second database copy is a
   passive replica for recovery only and MUST NOT serve control-plane requests
   or accept application writes.
2. **Second-host replication is the default.** Once
   `[control_plane_replication] enabled = true`, if an eligible second host is
   present in the cluster, the active control plane selects it as the
   replication peer by default without requiring S3 or operator copy steps. A
   single-host deployment has no peer target and reports `local_only`.
3. **S3 is optional in v1.** Upload of encrypted verified snapshot bundles to
   S3-compatible storage is disabled by default and configured explicitly. The
   format and job model reserve a `required` mode so S3 can become mandatory
   later without changing the artifact format; when the default flips is
   deferred. RustFS is the reference S3-compatible test target.
4. **Recovery is real and verifiable.** Restore/promotion verifies checksums
   and SQLite integrity, restores the credential-encryption key and CA/CP
   material, preserves the cluster identity, increments the cluster epoch, and
   mints a new control-plane instance id.
5. **Visibility is truthful.** The WebUI shows whether the peer holds a
   verified, durably acknowledged replication position. It never shows “in
   sync” merely because a connection exists, a snapshot was queued, or bytes
   were sent.
6. **No split brain.** The passive database is never an active control plane.
   Promotion is explicit and fenced; a returned old active host is rejected by
   the cluster-epoch/instance trust rules already designed in ADR-030.
7. **No host failover claim.** Existing VMs keep running during a control-plane
   outage; this ADR does not restart VMs on surviving hosts.

## Decision

### 1. Architecture

```text
node1 — active control plane                    node2 — passive peer
┌──────────────────────────────┐               ┌──────────────────────────────┐
│ chv-controlplane             │  mTLS agent   │ chv-agent                    │
│ SQLite (sole writer, WAL) ───┼── stream ────►│ passive artifact store       │
│ capture: base + commit-      │  ack position │ /var/lib/chv/control-plane-  │
│ ordered WAL/change records   │◄──────────────│ replication/<cluster_id>/    │
│ verified snapshots + bundle  │               │ optional read-only           │
│ S3 upload (optional)         │               │ materialization for verify   │
└──────────────────────────────┘               └──────────────────────────────┘
             │
             └── verified rollback/snapshot history (local + peer + optional S3)
```

**Single-writer invariant.** Exactly one active `chv-controlplane` process owns
the SQLite writer. The passive replica is stored as immutable encrypted
artifacts and, if materialized for verification, opened read-only. It is never
mounted as the active database path on node2 while node1 is active, and no
process on node2 serves API/gRPC against it.

**Control-plane replica vs. tenant backup.** The encryption key inside the
recovery bundle is the existing `/etc/chv/encryption.key` used for stored
credentials, not a key that makes the passive replica directly writable. The
passive replica is encrypted at rest by the replication bundle layer (defined
below) before it leaves the active host. The existing tenant backup tables and
501 routes are untouched.

**Peer target.** The active control plane selects one peer from enrolled,
non-removed cluster nodes:

1. `[control_plane_replication] peer_node_id` selects it explicitly.
2. If unset, eligible nodes are enrolled, non-removed nodes with a served
   `agent_endpoint_generation` that are not the active control-plane host.
   Select the lowest `node_id` ascending deterministically. In the expected
   two-host node1 ↔ node2 deployment this automatically selects node2.
3. If there is no eligible second host (single-host, or only removed/revoked
   nodes), status is `local_only`; local verified snapshots and optional S3
   still operate.
4. If the configured peer is removed, revoked, or does not serve an endpoint,
   status is `degraded` with `CP_REPLICATION_PEER_UNAVAILABLE`; the active host does not
   silently switch to a different peer while the configured one is present.
   An operator override changes `peer_node_id`; switching creates a new
   generation on the new peer.

The peer channel reuses the existing mTLS control-plane-to-agent transport
(ADR-029) and the per-node credential/identity model. A new agent-side
receive/ack RPC is required; this ADR does not add SSH, rsync, shared NFS
writes to SQLite, or a second control-plane listener.

**Per-host storage.** Artifacts live outside `runtime_dir` in dedicated
directories (proposed peer path
`/var/lib/chv/control-plane-replication/<cluster_id>/` and active/local backup
path `/var/lib/chv/backups/control-plane/`). Files are owner-only (`0600`,
root/service-owned), written as a temporary file, `fsync`ed, verified, and
atomically renamed with a directory `fsync`. The peer agent provides durable
storage, retention, and listing; it does not interpret application state or
open the SQLite snapshot writable.

### 2. Replication stream

Replication is a base snapshot plus a committed change stream, not a live copy
of the SQLite file:

1. **Base generation.** A generation starts from a consistent online SQLite
   snapshot (SQLite backup API or `VACUUM INTO`, verified with
   `PRAGMA integrity_check`) and a manifest carrying the generation id, schema
   version, SQLite page/format metadata, SHA-256, size, and creation time.
   Every schema migration and every local checkpoint that would recycle
   unshipped WAL MUST start a new generation boundary.
2. **Continuous stream.** After the base, the active control plane streams
   committed frames/change records for the generation. The capture MUST obey
   SQLite's locking/checkpoint rules (for example, a checkpoint-safe WAL reader
   with retained segments, or an equivalent commit-ordered change log produced
   in the same transaction). It MUST NOT race a checkpoint or ship a torn live
   `.db`/`-wal` pair. The chosen capture mechanism is an implementation detail
   behind a single store capture boundary; the invariants below are normative.
3. **Position.** Every stream record has a monotonic position within a
   generation. A position is acknowledged only after the peer has verified
   and durably stored it. The pair `(generation, position)` is the truth source
   for lag, retention, and the WebUI indicator.
4. **Retention and gaps.** WAL segments/frames required by the peer are kept
   until the peer acknowledges them or retention decides to start a fresh base
   generation. A checksum failure, sequence gap, or incompatible generation
   places replication in `restore_required`; the active CP MUST NOT silently
   skip ahead or overwrite the last good replica.
5. **Materialization.** The peer stores immutable verified records. It MAY
   materialize a read-only standby DB from a contiguous verified generation +
   stream for restore checks, but never opens it writable and never serves
   control-plane traffic from it.
6. **Ack durability.** An ack means: artifact bytes were received, checksum
   and framing verified, written to a temporary file, `fsync`ed, atomically
   renamed into the peer store, and the containing directory `fsync`ed. A
   connection-level “bytes received” signal or an unverified write is never an
   ack.

### 3. Verified snapshots and recovery bundle

Periodic verified snapshots are mandatory even with continuous replication so
a corrupted stream, bad generation, or operator error has a known-good
rollback point:

- Default snapshot interval: 15 minutes, local retention 96 copies (matching
  the cluster control-plane design), in addition to existing pre-migration
  backups (`MAX_BACKUPS = 10`). Retention is count- and/or age-based and never
  deletes the newest verified local/peer copy. Every verified periodic
  snapshot bundle is replicated to the selected peer by default and requires
  a durable ack; S3 upload is an additional optional copy.
- A snapshot bundle contains the SQLite snapshot, the control-plane credential
  encryption key (`/etc/chv/encryption.key`), control-plane TLS/certificate
  and CA material (including the node CA), and `cluster_identity` (DB record
  and `/etc/chv/cluster_id` where present). A bundle missing required material
  fails verification.
- The bundle is encrypted client-side before it leaves the active host. A
  dedicated 32-byte backup recovery key, provisioned separately from the
  bundle, wraps a random per-bundle data-encryption key; payload chunks use
  authenticated encryption (AES-256-GCM with a per-bundle key derived from a
  random data key). The normative custody default is operator/offline custody
  plus the active host's runtime copy at `recovery_key_file`; the passive
  peer MUST NOT hold a copy by default. A passive-peer copy is permitted only
  as an explicit operator opt-in profile with documented compensating
  controls (for example sealed storage/HSM and separated access), because
  keeping key and ciphertext on one host defeats the threat model. The
  recovery key is never uploaded to S3 and is not included inside the bundle;
  losing it means the bundle is unrecoverable. The existing
  `/etc/chv/encryption.key` inside the bundle is not reused as the
  bundle-encryption key.
- Every artifact has a manifest with SHA-256 per object, bundle-level
  integrity, schema version, cluster id, generation, and timestamp. A
  checksum or integrity failure quarantines the artifact and fails the backup
  run; it is never a warning.
- Snapshots and stream artifacts are immutable once assigned an object id.
  Re-uploading the same object id with identical bytes is idempotent; a
  different digest for the same object id is a conflict and fails closed.

### 4. S3 optional target

- `[control_plane_replication.s3]` is disabled by default. When enabled it
  uses an S3-compatible endpoint/bucket/prefix, region, path-style option, and
  credential source following the existing `aws-sdk-s3` conventions.
- The optional S3 target uploads verified periodic snapshot bundles, not
  plaintext key material and not every WAL frame in v1. Continuous WAL
  shipping is to the peer; S3 provides an additional off-host verified
  snapshot history.
- Upload uses `PutObject` with the same encrypted bundle already verified
  locally/on the peer. S3 MUST NOT receive plaintext CA keys, certificates, or
  the encryption key. TLS is required for S3/HTTP (D-CL7).
- `required = false` is the default: an S3 failure records a degraded S3
  target state and surfaces in separate S3 metrics and a separate S3-degraded
  alert, but does not fail the local/peer backup and does not change the WebUI
  replication indicator. Setting `required = true` later makes S3 failure fail
  the backup run and raises a separate S3 alert without changing the artifact
  format or worker flow.
- RustFS is the reference test endpoint for S3-compatible qualification; tests
  MUST NOT depend on AWS-only features or credentials.

### 5. Restore, rollback, and promotion

Recovery is explicit, operator-initiated, and fenced:

1. **Stop/fence the old active control plane.** Confirm its process is stopped
   and it cannot write or serve requests; network-fence or power-fence the host
   if needed. Never start two active control planes against the same cluster
   identity. The old host is not allowed to return as an active writer.
2. **Select the newest verified point.** Prefer the peer's contiguous verified
   generation/stream if it is newer than the latest snapshot; otherwise use the
   newest verified local/peer/S3 snapshot within retention. Verify manifest,
   checksums, and `PRAGMA integrity_check` before promotion. A gap or checksum
   failure refuses promotion; it does not fall back to unverified bytes.
3. **Restore the bundle.** Restore SQLite, matching `/etc/chv/encryption.key`,
   certificates/CA, and `cluster_identity`. Without the matching key, stored
   node/agent/S3 credentials are unreadable and dispatch fails closed.
   Re-issue certificates that expired between the restore point and recovery.
4. **Mint new authority.** Promotion MUST use a real
   `chv-controlplane adopt --new-instance` implementation that increments
   `cluster_epoch` and mints a new `cp_instance_id`, then distributes the
   operator-signed trust update to every agent before the new CP serves. This
   command does not exist today and is an E14 deliverable.
   - `--trust-update-out <path>` emits a canonical trust payload
     (`schema_version`, `cluster_id`, `previous_epoch`, `new_epoch`,
     `new_cp_instance_id`, `promotion_id`, `created_at`, digest). The operator signs it with a
     dedicated Ed25519 trust-signing key whose public key is pinned on each
     agent at enrollment (proposed `/etc/chv/trust-signing.pub`, root-owned).
     The private key is held offline by the operator and MUST NOT be stored in
     the control-plane DB, recovery bundle, S3, or passive peer.
   - Each agent verifies the pinned signature, `cluster_id`, and epoch
     monotonicity, atomically persists the updated `trusted_cp_instances` and
     minimum accepted epoch (with `fsync`), then returns a durable node-signed
     ack containing the artifact digest and `promotion_id`.
   - The new CP records an ack from every enrolled, non-removed agent in
     `cp_promotion_journal` before serving. Offline agents block start until
     the signed artifact is applied locally/offline and acked, or the node is
     already explicitly tombstoned/removed in the restored DB (excluding a
     live node is refused with `CP_PROMOTION_TRUST_INCOMPLETE`).
5. **Start and verify.** Start the restored control plane, confirm integrity
   and `Recovering → Ready`, verify agents converge with the same `cluster_id`,
   and confirm no VM was recreated. Reconcile in-flight operations per their
   journals; running VMs are not restarted by recovery.

**Rollback** uses the same path with an older verified snapshot/bundle and a
schema-compatible binary. Schema migrations remain forward-only: rollback is
restore-from-backup, and an older binary requires its matching restored DB and
the matching encryption key/CA material. Restoring a DB without its matching
`/etc/chv/encryption.key` is a failed restore, not a degraded success.

RPO for the management plane is the newest durably acknowledged replication
position or verified snapshot; it is not zero. RTO is the manual promotion and
restart time. When the peer is unavailable and S3 is disabled, RPO is the
local verified snapshot interval.

### 6. Split-brain and failure policy

- **Active CP host down:** VMs and tenant networking continue per ADR-006;
  new creates, migrations, and destructive topology mutations are unavailable.
  Node2 retains the last acknowledged replica. Promotion is manual after a
  stop/fence check.
- **Second host down:** local snapshots and optional S3 continue; replication
  is `degraded` and retried with bounded backoff. The product MUST NOT report
  an off-host copy as current until the peer reconnects and acknowledges the
  backlog. Retention MUST preserve all material after the last durably acked
  position. If quota/backpressure prevents preserving unacknowledged material,
  a new generation starts only after a verified base snapshot is durably
  acked; otherwise the node fails closed to `restore_required` rather than
  skip or delete unacknowledged frames.
- **S3 down:** no primary replication impact while `required = false`; S3
  status is separate.
- **Control-plane restart:** capture resumes from the last verified
  generation/position; the status is reset to `syncing` until the peer acks the
  current position. Never carry an old “in sync” indicator across a restart.
- **Dual control-plane prevention:** passive data is never served as active;
  promotion increments epoch and mints a new instance id; existing agent trust
  rules reject lower epochs and fail closed on equal epoch with a different
  instance id. Certificate revocation is not a data-plane fence.
- **Peer retention:** the active CP MUST retain every WAL/snapshot/stream
  artifact needed after the last durably acknowledged peer position and MUST
  NOT delete unacknowledged material until a newer verified generation base
  has been durably acknowledged by the peer. Peer-side retention deletes only
  artifacts older than retention and never the newest verified snapshot, and
  never deletes unacknowledged source material on the active host.

### 7. WebUI sync indicator

The active control plane exposes a read-only status projection (BFF/admin API,
polled or pushed by the existing UI state mechanism; the browser never reads
the database). The indicator is a global/control-plane status badge with a
detail view showing peer host, generation, acknowledged position, last verified
ack time, lag, last error, and separate optional S3 state.

Normative states:

| State | Meaning |
|---|---|
| `in_sync` | Peer durably acknowledged the active generation's current committed capture position within `in_sync_max_age_seconds`, with no open error or unacked commit |
| `syncing` | Feature enabled, peer selected/starting, or stream/snapshot in flight, or a new commit is not yet acknowledged; show last acked position and age/lag |
| `degraded` | Peer unreachable, ack stale beyond threshold, backlog growing, retention pressure, or replication error; show last acked point and error |
| `local_only` | Feature enabled and no eligible second host exists; local verified snapshots run |
| `disabled` | Top-level feature gate off; no replication or local snapshot schedule runs |
| `restore_required` | Gap, checksum mismatch, incompatible generation, or verified-artifact failure; persisted across restart; last good recovery point must be used |

“In sync” is computed only from a durable peer acknowledgement, never from a
socket state or upload attempt. To keep an idle control plane truthful, the
active CP sends a lightweight position probe over the same authenticated
receiver channel at least every `in_sync_max_age_seconds / 3` while idle; the
agent verifies its durable store contains contiguous artifacts through the
probed `(generation, position)` and returns a fresh durable ack. Any durable
ack (artifact or probe) refreshes `last_verified_ack_at`; `peer_ack_age` grows
when no fresh ack arrives and `in_sync` becomes `degraded` past the threshold.
S3 has its own state (disabled / pending / in_sync / degraded /
required_failed) so optional S3 failure does not make peer replication look
unhealthy. When the control plane is down the WebUI is unavailable; the peer
agent writes a local status/journal file for recovery triage. The BFF/UI must
never locally infer `in_sync` from API success.

### 8. Observability and audit

Replication emits metrics and audit events for: last acknowledged position,
lag bytes/seconds, peer availability, generation changes, checksum/gap
failures, backup/upload success/failure, promotion/restore actions, and
retention deletions. Secret material and artifact contents are never logged.
Canonical metric names are added to the D-CL12 dictionary and owned by E06/E14;
no document may invent a parallel metric name. Alerts cover peer unavailable or
lag/ack age beyond threshold, the `degraded` state (including retention pressure
or unsupported receiver), `restore_required`, separate S3 `degraded` state,
failed required S3, and an old or missing verified backup.

### 9. Non-goals

- Automatic failover, leader election, quorum-based promotion, or a second
  active control plane.
- Active-active or multi-writer SQLite, shared SQLite on NFS, or a consensus
  database.
- Host VM HA-lite, BMC/IPMI/Redfish fencing, automatic VM restart on
  survivors, or quorum-based VM ownership (the former ADR-034/E12 direction).
- Storage-level replication of guest volumes or cross-cluster/multi-site DR.
- Application-consistent guest backup; tenant backup remains ADR-036/E11.
- Claiming zero RPO or zero RTO; claiming S3 is mandatory before
  `required = true` is enabled and qualified.

## Consequences

### Positive

- Keeps SQLite and the single-writer, deterministic control-plane model while
  adding a second-host recovery copy with sub-snapshot-interval replication.
- Preserves partition autonomy: workloads and networking continue through a CP
  outage, and recovery does not require a three-node quorum or BMC fleet.
- Reuses the existing mTLS node relationship for peer transport instead of
  introducing SSH/rsync credentials.
- Makes protection state visible and auditable instead of leaving operators to
  guess whether the second host has a current copy.
- Leaves room for S3 to become mandatory later without changing artifact or
  status contracts.

### Negative / residual risks

- Promotion is manual, and management-plane RPO equals the replication lag or
  snapshot interval; a crash can lose recent management mutations.
- The passive host has a database copy containing encrypted credentials and a
  CA bundle; its storage must be protected with the same rigor as the active
  host, and bundle encryption/recovery-key custody must be managed.
- Capture must be checkpoint/WAL-aware; a naive file tailer is unsafe and is
  explicitly rejected. The capture implementation carries real correctness
  risk and needs crash/checkpoint/gap tests.
- A two-node deployment has no third voter/witness; this design does not claim
  automatic failover or quorum protection against a symmetric network
  partition. Manual fencing is mandatory before promotion.
- If the second host is lost while S3 is disabled, only the active host's local
  snapshot remains; S3 protection is opt-in until made mandatory.
- The existing pre-migration backup only copies the DB after a best-effort
  checkpoint and does not include the encryption key/CA; the new verified
  bundle path must not silently reuse it as a complete recovery artifact.

## Alternatives considered

| Alternative | Why rejected |
|---|---|
| HA-lite host failover (ADR-034/E12) | Requires 3+ voting nodes and BMC fencing, does not protect the CP database, and does not fit the two-host no-auto-failover deployment model. |
| Automatic CP failover with leader election | Adds consensus, fencing, endpoint failover, and CA distribution complexity; explicitly not required and increases split-brain risk. |
| Active/active control planes / SQLite on shared storage | Two SQLite writers corrupt the database; rejected by ADR-011's single-writer model. |
| Litestream/rqlite/LiteFS as an external database service | A new operational dependency and unqualified failure modes; the incremental design can implement checkpoint-safe capture behind the replication boundary without replacing SQLite. |
| Only periodic `VACUUM INTO` snapshots | Simpler, but RPO is the full backup interval and does not give continuous active-passive replication or a live sync indicator. Periodic snapshots remain the baseline. |
| Naive copying of the live `.db-wal` file | Races SQLite checkpoints/reset and can produce a torn or silently stale replica; forbidden. |
| Backup directly to the passive peer as the only copy, without verified snapshots | A corrupted stream or operator error has no rollback point; snapshots remain mandatory. |

## Implementation plan

Mapped to E14 and the cluster program waves (brief §6). The feature gate
`[control_plane_replication] enabled = false` defaults off; no capability is
claimed before E14/E13-style evidence.

**Wave 0 — Foundations and contracts**

- Add `[control_plane_replication]` config (feature gate default off,
  `peer_node_id`, snapshot interval, retention, recovery-key file path, peer
  storage path; `[control_plane_replication.s3]` disabled by default).
- Define the replication artifact/manifest contract and agent RPC in
  `proto/controlplane/control-plane-node.proto`; regenerate rust via
  `cargo build`.
- Add status data model/API shape (`GET /v1/control-plane/sync`) and `chvctl
  sync status` read command skeleton; no emitters/claims yet.
- Add metric names to D-CL12 and E06; implement `chv-errors` codes.

**Wave 1 — Local verified snapshots and bundle encryption**

- Periodic online snapshot scheduler (15 min, 96 retention) using SQLite
  online backup/VACUUM INTO, `PRAGMA integrity_check`, manifest/checksums,
  owner-only temp-file + fsync + rename.
- Bundle assembly (DB, `/etc/chv/encryption.key`, CA/CP certificates,
  `cluster_identity`) and client-side chunked encryption with separate recovery
  key custody.
- Store verified snapshot metadata in the CP DB; keep pre-migration backups
  separate. Add unit/crash tests for partial files, checksum mismatch, changed
  key, missing key, and retention.

**Wave 2 — Peer receiver and transport**

- Agent-side receive/list/read RPC with mTLS + per-node credential, idempotent
  object ids, digest conflict refusal, durable ack after fsync+Rename+dir fsync.
- Passive store layout under
  `/var/lib/chv/control-plane-replication/<cluster_id>/`; peer never opens
  snapshots writable and never serves control-plane traffic.
- Deterministic peer selection and status projection (`local_only`,
  `degraded`, `syncing`, `in_sync`, `restore_required`).

**Wave 3 — Continuous WAL/change stream**

- Checkpoint/WAL-aware capture with generation boundaries on migrations and
  checkpoint recycling; monotonic position and commit-aligned artifacts.
- Peer ack-driven retention; gap/checksum/generation mismatch fail-closed to
  `restore_required`; restart resets status to `syncing`.
- Crash/checkpoint/backpressure/idempotency tests, including peer offline and
  retention pressure.

**Wave 4 — Optional S3 target**

- Extend the existing `aws-sdk-s3` client/credential plumbing to upload
  verified encrypted snapshot bundles with `PutObject`; path-style option for
  RustFS.
- Optional failure does not gate peer/local replication; `required = true`
  switch changes failure gating without format change. RustFS qualification
  tests for upload, retry, checksum mismatch, and required-mode failure.

**Wave 5 — Restore and fenced promotion**

- Implement `chv-controlplane adopt --new-instance` / restore flow: select
  verified point, decrypt, restore DB + key + certs + cluster identity, verify
  integrity, increment `cluster_epoch`, mint new `cp_instance_id`, emit
  operator-signed trust update, and start only after trust distribution.
- Add `chvctl` status/restore commands, recovery runbook updates, and
  split-brain/stale-epoch refusal tests.

**Wave 6 — UI and observability**

- BFF/WebUI global status badge and detail view (peer, generation, acked
  position, last ack time, lag, error, separate S3 state), with no local
  inference of `in_sync`.
- Emit canonical metrics/audit events and alerts; verify no secrets in logs.

**Wave 7 — Qualification**

- Run the gates below on a two-host (and single-host/local-only) lab, then a
  second-host loss/long outage lane and a RustFS S3 lane; record evidence under
  `docs/evidence/cluster-1.0/` per E14.

## Qualification gates

Evidence artifacts under `docs/evidence/cluster-1.0/E14-control-plane-replication.md`
(and supporting files). A gate passes only with the artifact present and
reviewed; no UI/README claim before then.

1. **Single-host/local-only:** no eligible second host yields `local_only`,
   local verified snapshots still run, no S3 required.
2. **Automatic peer selection:** a two-host cluster with no explicit
   `peer_node_id` selects the non-CP node deterministically; a configured peer
   that disappears shows `degraded`, not a silent switch.
3. **Snapshot integrity:** periodic snapshots contain DB + encryption key +
   CA/CP certs + cluster identity, verify under `PRAGMA integrity_check`,
   reject missing key/checksum mismatch, and retain the newest verified copy.
4. **Continuous replication:** committed writes are streamed as a base +
   commit-ordered stream; a peer ack is durable across peer agent restart;
   a torn/live file copy cannot pass as an artifact.
5. **Crash/checkpoint:** kill the active CP and peer at multiple points
   (pre-ack, post-ack, mid-checkpoint, during schema migration); recovery
   resumes from the last verified generation/position with no silent gap;
   status never shows stale `in_sync` after restart.
6. **Backpressure/offline peer:** disconnect node2 beyond retention; backlog
   is bounded and a new verified generation is required instead of silently
   rotating/skipping; reconnect converges and indicators are truthful.
7. **Split-brain prevention:** start a copy of the passive DB without
   promotion/trust update; agents refuse it; promotion increments epoch and
   mints a new instance id; old CP returning is refused.
8. **Restore/promotion:** restore to node2 with matching recovery key and
   verify `cluster_id`, DB/key/certs, `Recovering → Ready`, agents converge,
   no VM recreation, and measured RPO/RTO (with manual stop/fence recorded).
9. **S3 optional and required switch:** RustFS upload of encrypted bundle
   succeeds; S3 outage with `required = false` leaves peer status and local
   backup healthy with separate S3 degraded state; with `required = true`
   backup run fails and alerts, without format change.
10. **WebUI truthfulness:** the enabled replication states plus `disabled` can
    be observed; `in_sync` appears
    only after durable ack of the current committed capture position; peer
    outage shows `degraded`; S3-only failure does not masquerade as peer
    failure; browser never reads SQLite.
11. **Control-plane outage:** running VMs and guest networking survive the
    full CP outage; management mutations are denied; no VM is restarted; after
    restart/recovery agents reconnect and flush.
12. **Evidence:** exact commit/version, topology, commands, observed results,
    failing lines for negative tests, and what was not run are recorded.

## Related documents

- [ADR-011 — Single-Node Control Plane with SQLite](011-single-node-controlplane.md)
- [ADR-030 — Cluster Topology and Control-Plane Availability](030-cluster-topology-and-control-plane-availability.md)
- [ADR-034 — HA-Lite: Fencing and Failure Recovery](034-ha-fencing-and-failure-recovery.md) (superseded by this ADR)
- [ADR-036 — Backup and Restore Architecture](036-backup-and-restore-architecture.md) (tenant data; distinct scope)
- [ADR-029 — Multi-Host Dispatch](029-multi-host-dispatch.md)
- [Control-plane replication spec](../cluster/control-plane-replication-spec.md)
- [Control-plane replication contract](../contracts/chv-control-plane-replication-v1.md)
- [E14 epic](../../plans/epics/cluster-1.0/E14-control-plane-replication.md)
- [Cluster control-plane spec](../cluster/cluster-control-plane-spec.md)
- [Canonical cluster decisions](../../plans/2026-12-08-cluster-canonical-decisions.md)
