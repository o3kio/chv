---
title: "E14 — Active-passive control-plane replication and recovery"
labels:
  - p2
  - pre-production
  - security
  - data-protection
program: cluster-1.0
wave: 7
depends_on:
  - E01
  - E02
  - E06
  - E09
  - E11
---

## 1. Summary

Replace the superseded HA-lite host-failover direction with active-passive
replication of the control-plane SQLite database to a passive second host:
verified snapshot bundles, continuous commit-ordered stream replication with
durable peer acknowledgement, optional S3 upload, manual fenced restore and
promotion, and a truthful WebUI sync indicator.

## 2. Goal

The active control plane remains the sole SQLite writer. When a second host is
enrolled, it receives verified encrypted replication artifacts by default and
durably acknowledges a position; the WebUI reports `in_sync` only from that
durable acknowledgement. Recovery is a manual, fenced restore that increments
`cluster_epoch` and mints a new `cp_instance_id`, with no split brain.

## 3. Scope

- `[control_plane_replication]` config/gate (default off), deterministic peer
  selection, feature separation from `[ha]`/`[backup]`.
- Periodic verified SQLite online snapshots (15 min/96 retention baseline
  plus existing pre-migration copies), bundle assembly (DB, `/etc/chv/encryption.key`,
  CA/CP certs, cluster identity), manifest/checksums, and client-side
  encryption with a separate recovery key.
- Continuous checkpoint-safe commit-ordered WAL/change streaming with
  `(generation, position)`, durable peer acknowledgement, retention, and gap/
  checksum fail-closed `restore_required`.
- Agent-side receiver/storage RPC over the existing ADR-029 mTLS listener;
  passive peer never serves CP traffic or writes SQLite.
- Optional S3-compatible upload of verified encrypted bundles (`required`
  switch reserved; RustFS reference), separate S3 state and alerts.
- Prerequisite `cluster_identity`/`cluster_epoch`/`cp_instance_id` and agent
  trust enforcement (ADR-030 D-CL5), offline-held pinned operator trust key +
  signed trust-update/ack flow, plus `chv-controlplane adopt --new-instance`
  fenced restore/promotion.
- Read-only `GET /v1/control-plane/sync`, `chvctl sync status`, metrics/audit/
  alerts, and global WebUI sync indicator with peer/lag/error/separate S3
  details.
- Runbooks/OPERATIONS update and qualification evidence for all ADR-051 gates.

## 4. Non-goals

- Automatic failover, leader election, quorum promotion, or a second active
  control plane.
- Active-active/multi-writer SQLite, shared SQLite on NFS, or a consensus DB.
- Superseded HA-lite host fencing, BMC/IPMI/Redfish VM restart, or automatic
  VM failover (E12).
- Tenant VM/volume backup/restore (`chv-backup-restore-v1`, E11) or reuse of
  `backup_jobs`/`backup_schedules`/`/v1/backups/**`.
- Guest application consistency, cross-cluster/multi-site DR, or zero RPO/RTO.

## 5. Dependencies

- E01 (mTLS agent transport/identity), E02 (node lifecycle/tombstones), E06
  (metrics/alert dictionary and evidence), E09 (shared-storage live migration
  passes M4 before E14 starts; E14 must not unpin live-migration acceptance),
  E11 (tenant backup engine; E14 does not call E11 execution paths or reuse
  `backup_jobs`/`backup_schedules`/`/v1/backups/**`, and uses a separate
  `[control_plane_replication]` gate and recovery key; E11's key-separation
  and contract boundary must land first).
- Reuses ADR-029 transport/credential invariants; does not add SSH/rsync.

## 6. Design

A base snapshot starts a generation; commit-ordered stream artifacts follow
with monotonic positions. A position is acknowledged only after the peer writes
a temp file, verifies checksum/framing/continuity, `fsync`s, atomically renames
it, and `fsync`s the directory. The active CP persists the acked point and
derives `in_sync` only from a fresh durable ack of the current committed
position. A schema migration, checkpoint/WAL recycling, or retention pressure
starts a new generation after a verified base snapshot is acked. Gaps,
checksum failures, or incompatible generations fail closed to
`restore_required`.

Snapshot bundles contain the SQLite snapshot, `/etc/chv/encryption.key`,
configured CA/CP certificate/key material, and cluster identity; they are
encrypted client-side with a random per-bundle DEK wrapped by a separate
recovery key that never enters the bundle or S3. The feature gate is off by
default (`disabled`). When the gate is enabled and an eligible second host is
enrolled, it is selected deterministically and used by default without S3;
otherwise status is `local_only` and local verified snapshots run. S3 is
disabled by default, never gates peer/local replication while
`required = false`, and can become mandatory later without changing the
artifact format.

Promotion is offline and manual: confirm the old active CP is stopped and
fenced, verify the newest contiguous snapshot/stream point, restore DB + key +
certs + cluster identity, run `chv-controlplane adopt --new-instance` to
increment `cluster_epoch` and mint a new `cp_instance_id`, then emit and sign
the canonical trust payload with the offline operator key pinned on agents.
Each enrolled, non-removed agent verifies signature/`cluster_id`/epoch, durably
persists the updated trust set + minimum epoch, and returns a node-signed ack;
the new CP records every ack before serving (`CP_PROMOTION_TRUST_INCOMPLETE`
otherwise; offline agents must apply locally/offline and ack or already be
tombstoned/removed). The passive peer never serves API/gRPC or opens SQLite
writable; agents reject lower epochs and fail closed on equal epoch with a
different instance id.

### Files and crates

- `crates/chv-config/src/lib.rs` (replication/S3 config, fail-closed validation)
- `crates/chv-controlplane-store/src/**` and `cmd/chv-controlplane/migrations/<next-free>_control_plane_replication.sql`
- `crates/chv-controlplane-service/src/**` (coordinator, snapshots, capture,
  S3 upload, status, health/readiness role gating)
- `crates/chv-agent-core/src/**` (passive receiver/storage RPC)
- `proto/controlplane/control-plane-node.proto` or new additive replication
  proto; `proto/webui/webui-bff.proto` status messages; regenerate via
  `cargo build --workspace`
- `crates/chv-webui-bff/src/**` (`GET /v1/control-plane/sync`, viewer-gated)
- `cmd/chv-controlplane/src/**` (`adopt --new-instance`, snapshot verify)
- `cmd/chvctl/src/**` (`sync status`)
- `crates/chv-observability/src/**` and `monitoring/rules/chv.yml`
- `ui/src/lib/**` and `ui/src/lib/components/shell/TopCommandBar.svelte`
- `docs/runbooks/control-plane-dr.md`, `docs/OPERATIONS.md`, and E14 evidence

## 7. Work breakdown

1. Add config/gate and contracts; implement `cluster_identity`,
   `cluster_epoch`/`cp_instance_id`, agent trust enforcement, and
   `adopt --new-instance` prerequisite.
2. Local verified snapshot scheduler, SQLite online snapshot/integrity,
   manifest/checksums, bundle assembly and key hierarchy/encryption.
3. Agent passive receiver/storage RPC, deterministic peer selection, durable
   ack, retention, and status projection.
4. Checkpoint-safe continuous stream with generation/position, gap/checksum
   fail-closed behavior, restart status reset, and backpressure.
5. Optional S3 upload with TLS/path-style/RustFS, separate `required` switch
   and state/alerts.
6. Fenced restore/promotion CLI + runbook, trust update, split-brain tests.
7. BFF status API, `chvctl sync status`, metrics/audit/alerts, WebUI indicator
   and detail view.
8. Qualification evidence and E13 integration; no claim before review.

## 8. Error handling

Typed codes are owned by [`chv-control-plane-replication-v1`](../../../specs/contracts/chv-control-plane-replication-v1.md)
§11: `CP_REPLICATION_CONFLICT`, `CP_REPLICATION_GAP`,
`CP_REPLICATION_CHECKSUM_MISMATCH`, `CP_REPLICATION_PEER_UNAVAILABLE`,
`CP_REPLICATION_CAPACITY_EXHAUSTED`, `CP_REPLICATION_UNSUPPORTED`,
`CP_S3_REQUIRED_FAILED`, `CP_RESTORE_KEY_MISSING`,
`CP_RESTORE_INTEGRITY_FAILED`, `CP_PROMOTION_FENCE_REQUIRED`,
`CP_PROMOTION_EPOCH_CONFLICT`, `CP_PROMOTION_TRUST_INCOMPLETE`. All fail
closed; partial/unverified artifacts are never advertised and
`restore_required` is never cleared by retry alone.

## 9. Tests and evidence

- Unit: state derivation/one-hot metrics, peer selection, durable ack
  loss/retry, digest conflict/gap, bundle missing/wrong key/checksum, retention,
  generation boundaries, manifest/version compatibility.
- Integration: snapshot → bundle → encrypted upload → peer durable ack → restart
  resets status; peer offline beyond retention starts new generation only after
  verified base ack; checksum/gap → `restore_required`; passive receiver
  refuses writable/service behavior.
- Integration: crash at pre-ack/post-ack/mid-checkpoint/during migration;
  restore with matching/mismatched key and CA; `adopt --new-instance` epoch/
  instance/signed trust payload + per-agent ack (including offline-agent block
  and refusal of live-node exclusion) and stale/equal-epoch refusal; no VM
  recreation; idle position probe keeps `in_sync`/ack age truthful.
- S3 lane: RustFS upload, retry, checksum rejection; `required=false` outage
  leaves peer state healthy with separate S3 degraded; `required=true` fails
  backup and alerts; TLS refusal for plain HTTP.
- UI/CLI: all five enabled states plus `disabled` observable, `in_sync` only
  after durable ack, peer outage shows `degraded`, S3-only failure does not
  masquerade as peer failure, `chvctl sync status` contract rows.
- Evidence: `docs/evidence/cluster-1.0/E14-control-plane-replication.md` with
  exact commit/version, topology, commands, observed results, negative-test
  failing lines, measured RPO/RTO, and what was not run.

## 10. Risks and rollback

- Risk: naive WAL copying produces torn/stale replica. Mitigation:
  checkpoint-safe capture with retained WAL/change log, crash tests.
- Risk: split brain after copied DB starts. Mitigation: passive never serves,
  explicit fence confirmation, epoch increment/new instance/trust update; agents
  fail closed on stale/ambiguous authority.
- Risk: loss/mismanagement of recovery key or credential key. Mitigation:
  separate key hierarchy, missing/wrong key fails closed, documented custody.
- Risk: S3 failure mistaken for peer failure. Mitigation: separate state,
  metrics, alert, and UI row.
- Rollback: disable `[control_plane_replication]` and/or S3; keep verified
  artifacts for inspection/retention; revert binary and retain schema-compatible
  data; UI must never retain stale `in_sync`. No automatic deletion.

## 11. References

- [`docs/specs/adr/051-active-passive-control-plane-replication.md`](../../../specs/adr/051-active-passive-control-plane-replication.md)
- [`docs/specs/cluster/control-plane-replication-spec.md`](../../../specs/cluster/control-plane-replication-spec.md)
- [`docs/specs/contracts/chv-control-plane-replication-v1.md`](../../../specs/contracts/chv-control-plane-replication-v1.md)
- [`docs/plans/2026-12-08-cluster-canonical-decisions.md`](../../2026-12-08-cluster-canonical-decisions.md)
- [`docs/specs/adr/011-single-node-controlplane.md`](../../../specs/adr/011-single-node-controlplane.md) (amended)
- [`docs/specs/adr/030-cluster-topology-and-control-plane-availability.md`](../../../specs/adr/030-cluster-topology-and-control-plane-availability.md) (amended)
- [`docs/runbooks/control-plane-dr.md`](../../../runbooks/control-plane-dr.md)

**No capability claim.** Until E14 and E13 qualification evidence passes, no
document, UI string, or release note claims CP replication, automatic failover,
or production DR capability.
