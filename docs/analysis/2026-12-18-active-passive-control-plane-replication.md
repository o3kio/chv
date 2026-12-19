# Active-Passive Control-Plane SQLite Replication — Design Analysis

**Date:** 2026-12-18
**Scope:** Replace the proposed HA solution with active-passive replication of
the control-plane SQLite database, verified periodic backups to the second host
by default, optional S3 upload in v1 that can become mandatory later via
`required = true` (default-flip deferred), manual fenced promotion, and a
truthful WebUI sync indicator.
**Decision:** [ADR-051](../specs/adr/051-active-passive-control-plane-replication.md)
(Proposed). Design-only; no implementation or capability claim.

## 1. Executive summary

CHV's control plane is one `chv-controlplane` process with one SQLite database
in WAL mode (ADR-011). The cluster program currently splits availability into
two unrelated pieces:

1. ADR-030 describes a **cold standby** restored from a manually copied
   database and certificates, with no off-host transport and management RPO
   equal to the backup interval. It declares control-plane HA out of scope.
2. ADR-034/E12 describes **HA-lite host failover** for VMs: a quorum of at
   least three voters, BMC/IPMI/Redfish fencing, and cold-restarting VMs from a
   failed host. It does not protect the control-plane database, requires
   hardware most target sites do not have, and conflicts with a two-host
   active-passive deployment.

Neither gives the requested outcome. The requested design keeps SQLite and the
single-writer model but adds one passive, non-serving replica on a second host:
the active control plane captures checkpoint-safe committed changes and
periodically verified encrypted snapshot bundles; the second host receives and
durably acknowledges them through the existing mTLS agent channel. Recovery is
an explicit manual, fenced promotion that increments `cluster_epoch` and mints
a new `cp_instance_id`. S3 upload of verified bundles is optional in v1 and
can be made mandatory later by enabling `required = true` without a format
change (when the default flips is deferred). The WebUI reports `in_sync`
only after the peer durably acknowledges the active committed capture position.

This replaces HA-lite host failover as CHV's proposed HA direction while
preserving ADR-011's single active writer, ADR-006 partition autonomy,
ADR-029 transport invariants, ADR-030 membership/liveness/identity invariants
(where not explicitly amended), and ADR-036 tenant-backup separation.

## 2. Current-state evidence

Verified in the tree:

| Area | Observed reality | Consequence |
|---|---|---|
| Control-plane DB | One SQLite file, WAL, `synchronous=NORMAL`, sole writer; startup `PRAGMA integrity_check(1)` | Single-writer model is load-bearing; passive copy must never be opened writable or served. |
| Automatic CP backup | Only pre-migration copy under `/var/lib/chv/backups/` keeping 10; best-effort `wal_checkpoint(TRUNCATE)` then raw file copy; no checksum/manifest/integrity verification, no periodic scheduler, no encryption | Not a complete or verified DR artifact; does not include the credential key or PKI. |
| Credential key | `/etc/chv/encryption.key` (64 hex chars, `0600`); encrypts stored node/agent/S3/NetBox credentials; installer never regenerates it | A restore without the matching key is not a usable restore; the key must be in the encrypted bundle. |
| PKI | Single-host `/etc/chv/certs/`; multi-host `/etc/chv/pki/` (three CAs: node CA, CP server CA, CP client CA, plus CP server/client leaves) | Backup paths must derive from effective config and cover both layouts; runbooks cover both `/etc/chv/certs/` and `/etc/chv/pki/`. |
| Off-host transport | `BackupShipper` implements only S3 `delete`; accepts plain HTTP; no upload/get/list/manifest | Cannot upload CP bundles as-is; TLS enforcement and PutObject are required; do not reuse tenant trait unchanged. |
| Tenant backup | `backup_jobs`/`backup_schedules` are VM/volume oriented; execution hard-fenced `501 NOT_IMPLEMENTED`; retention still runs | CP replication must use separate tables/routes/worker and leave the tenant fence untouched. |
| mTLS agent channel | ADR-029 CP→agent mTLS with per-node credential exists, code-supported but unqualified; no backup/receiver RPC | Reuse for encrypted artifact receiver only; add an additive RPC on the existing listener. |
| Cluster identity/promotion | ADR-030/D-CL5 require `cluster_identity`, `cluster_epoch`, `cp_instance_id`, `trusted_cp_instances`, and `chv-controlplane adopt --new-instance`; none exists in code | Promotion cannot be safely claimed until these are implemented in E14. Instance lock only covers same DB path. |
| UI/API status | No replication/sync/restore-required state; tenant backup page is a 501 fence | New BFF read-only status endpoint, viewer-gated, typed states, no direct DB access. |
| S3 optional switch | No config; `[ha]`/`[backup]` feature gates exist but are wrong semantic owners | New `[control_plane_replication]` and `.s3` config blocks, default off. |

## 3. Binding decisions for the replacement

1. **Sole active source.** The active control-plane SQLite database is the only
   writer and source of truth. The passive peer stores encrypted artifacts and
   only materializes read-only for verification if supported; it never serves
   API/gRPC, runs CP workers, dispatches agents, or accepts writes.
2. **Replication form.** Periodic verified snapshot bundles are the baseline
   and rollback point; continuous checkpoint-safe commit-ordered stream
   artifacts provide near-zero RPO. A generation starts from a verified base
   snapshot and changes at schema migration, WAL/checkpoint recycling, or
   retention boundary. `(generation, position)` is the durable truth.
3. **Durable ack.** Peer ack occurs only after receive → verify framing/digest →
   temp write → `fsync` → atomic rename → directory `fsync`. Socket state or
   bytes sent never counts. Gaps/checksum/generation mismatch fail closed to
   `restore_required`, persisted across restart.
4. **Second host by default.** If an eligible second host exists, it is selected
   deterministically (explicit `peer_node_id` wins; otherwise lowest `node_id`
   among enrolled, non-removed, endpoint-serving nodes that are not the active
   CP host). No candidate → `local_only`. A configured unavailable peer →
   `degraded`, never a silent switch.
5. **Bundle contents and key separation.** Verified bundles contain SQLite,
   `/etc/chv/encryption.key`, configured CA/CP certificate/key material, and
   cluster identity. They are client-side encrypted with a per-bundle DEK
   wrapped by a separate recovery key that is never in the bundle or S3;
   default custody is operator/offline plus the active host's runtime copy, and
   a passive-peer copy is explicit opt-in only. The credential key must not
   protect the bundle itself. Host config, JWT/session secrets, and
   agent-local `node-credential.json` are excluded.
6. **S3 optional in v1; can become mandatory later.** Disabled by default.
   Uploads only verified encrypted bundles (`PutObject`, TLS required,
   path-style for RustFS). `required = false` keeps S3 failure in a separate S3
   state and never changes peer replication state; `required = true` fails the
   backup run and alerts without format change. When the default flips is
   deferred.
7. **Manual fenced promotion.** Stop/fence the old active CP with recorded
   confirmation; select newest verified point; verify manifest/checksum/
   decryptability/`PRAGMA integrity_check`; restore DB + key + certs + identity;
   run `chv-controlplane adopt --new-instance` to increment `cluster_epoch` and
   mint a new `cp_instance_id`; sign the canonical trust payload with the
   offline operator key pinned on agents, have every enrolled non-removed agent
   apply it durably and ack, import all acks before start, then confirm
   `Recovering → Ready` with no VM recreation. No automatic
   failover/election/quorum promotion.
8. **Truthful UI.** Server-owned states: `in_sync`, `syncing`, `degraded`,
   `local_only`, `restore_required` (plus `disabled` for feature gate off), with
   peer/generation/acked position/last ack time/lag/last error and a separate S3
   state. `in_sync` only from fresh durable ack of the current committed
   position; CP restart resets to `syncing`.
9. **Preserved invariants.** ADR-006 partition autonomy (workloads/network keep
   running; management mutations/migration unavailable during CP outage),
   ADR-029 mTLS/per-node credentials, ADR-030 membership/liveness quorum and
   identity trust, ADR-034/036-not-applicable tenant separation, and
   forward-only SQLite migrations.

## 4. Contradictions found and resolutions

| Conflict | Current source(s) | Resolution |
|---|---|---|
| “No replication / no multi-instance” vs passive replica | ADR-011 L19/L38–39/L44; ADR-030 L15–17; brief D2 | Amend ADR-011 to distinguish no leader election/active-active from one passive non-serving replica; ADR-030 points to ADR-051. |
| “CP HA out of scope; no write-ahead shipping” vs continuous stream | ADR-030 §3/§6/§8; cluster CP spec §3/§12.2; canonical D-CL5 | ADR-051 replaces cold-standby-only model with active-passive replication; cold-standby restore remains fallback. ADR-030 §6/§8 rewritten as amended. |
| HA-lite host failover vs two-host no-auto-failover | ADR-034; E12; `ha-failover-spec`; `chv-ha-policy-v1`; brief D6/G8; program plan | Supersede ADR-034/E12 host-fencing/VM-restart direction with ADR-051/E14. Scope “2-node refuses HA” to VM HA-lite voter quorum only; CP active-passive pair is not HA-lite. Membership quorum/identity invariants retained. |
| Management RPO ≤1h vs continuous replication | cluster CP spec §12.1; ADR-030 §6 | Redefine management RPO as newest durable ack / verified snapshot (≤15 min snapshot fallback), RTO manual promotion; no zero claim. |
| “No off-host transport” vs peer default + optional S3 | cluster CP spec §12.2 | Replace with peer-default verified artifact replication and optional S3; update runbook/OPERATIONS. |
| Tenant backup `501` fence conflated with CP backup | DEPLOYMENT-ARCHITECTURE UC-9; status.yaml backup row; E11/E12 docs | Keep tenant fence/route/table unchanged; add separate CP replication design-only capability/status row and contract; E14 owns CP backup. |
| Promotion path missing | ADR-030/D-CL5/CP spec reference `adopt --new-instance` but binary only accepts config/--version | Explicitly mark command and `cluster_identity`/trust enforcement as E14 prerequisites; no promotion claim before implementation/evidence. |
| Audit/outbox “no replication/second dispatcher” wording | audit-log component spec; audit-outbox runbook | Passive replica may receive audit rows, but only one active dispatcher/writer exists; promotion recovery/outbox semantics documented and no second dispatcher. |
| UI has no contract/metric/data model | canonical D-CL12; chv-cluster-api-v1; alerts doc | Add CP replication contract, BFF status shape, D-CL12 metric names, E06/E14 alert ownership, all five enabled states plus `disabled`. |

## 5. Document-by-document reconciliation

### New artifacts

- `docs/specs/adr/051-active-passive-control-plane-replication.md` — normative
  decision, implementation plan, qualification gates.
- `docs/specs/cluster/control-plane-replication-spec.md` — component spec.
- `docs/specs/contracts/chv-control-plane-replication-v1.md` — API/proto/CLI/
  manifest/error/data/metrics contract.
- `docs/plans/epics/cluster-1.0/E14-control-plane-replication.md` — replacement
  epic.
- `docs/analysis/2026-12-18-active-passive-control-plane-replication.md` — this
  analysis.

### Existing binding documents amended or marked superseded

- **ADR-011** — status amended by ADR-051; qualify no-replication/no-multi-instance
  language; DR guardrail references ADR-051.
- **ADR-030** — relationship/status amended by ADR-051; §3 availability story,
  §5(c) split-brain, §6 standby/restore, §8 out-of-scope, consequences,
  alternatives, qualification QG5/6, related docs. Membership/quorum/identity
  unchanged except 2-node statement scoped to VM HA-lite.
- **ADR-034** — marked superseded by ADR-051 with historical content retained.
- **ADR-036** — cross-reference only: CP database/PKI backup is owned by
  ADR-051, not ADR-030 cold standby; tenant scope/fence unchanged.
- **Canonical decisions** — D-CL4 quorum clarified as membership/VM HA only
  (not CP replication/promotion; passive CP not a voter); D-CL5 promotion
  includes replica/snapshot restore and fence confirmation; D-CL6 notes tenant
  backup scope and points to CP contract; D-CL10 distinguishes CP
  `cluster_epoch` from VM/volume ownership epochs; D-CL12 adds CP replication/
  S3/snapshot metric names; add D-CL13 for active-passive CP replication.
- **Program brief / program plan** — replace HA-lite goal/D6/E12 queue with
  active-passive CP replication (E14), update risk R7/R12, non-goals, issue
  conventions, DAG/milestone/issue references; keep “no automatic failover” and
  no capability claim rules.
- **Cluster control-plane spec** — scope/authority/terminology/architecture/
  failure/security/observability/RTO/RPO/backup/rollback/qualification/open
  questions updated for ADR-051.
- **HA spec / HA policy contract / E12** — mark superseded direction; scope
  two-node voter-quorum refusal to VM HA-lite only; link E14.
- **Cluster API contract** — replace “no replicated SQLite” non-goal with
  single-writer active-passive distinction; add status/role fields pointer to
  replication contract; preserve health semantics.
- **Backup/restore contract/spec/E11** — update CP backup pointer to ADR-051;
  preserve tenant scope/fence.
- **Cluster qualification spec / cluster alerts / E13** — add CP replication,
  fence/promotion, peer ack/lag, S3 optional/required, and UI truthfulness
  scenarios/metrics/alerts; keep VM HA rows scoped or removed consistently with
  supersession; replace E12 dependency with E14.
- **OPERATIONS / control-plane DR / full-site recovery / audit docs** —
  document pre-migration vs verified snapshots vs peer/S3, recovery key/credential
  key, `/etc/chv/pki` coverage, passive peer, fence/promotion prerequisites, no
  `rm` of live DB, no 501 schedule query, audit single-dispatcher clarification.
- **Indexes / release status / evidence index** — add ADR-051, contract, E14
  rows; keep generated status blocks synchronized via
  `python3 -B scripts/check-release-status.py --write`; keep frozen historical
  release matrices untouched.

## 6. Non-goals and rejected alternatives

- Automatic CP failover, leader election, consensus DB, active-active/multi-writer
  SQLite, SQLite-over-NFS, Kubernetes leader-elected singleton.
- HA-lite host VM restart/BMC fencing (superseded direction).
- Litestream/rqlite/LiteFS as an external service (new operational dependency
  and unqualified failure modes; checkpoint-safe capture can be implemented
  behind the store boundary without replacing SQLite).
- Naive live `.db`/`-wal` copying (torn/stale replica hazard).
- Snapshot-only design (large RPO and no continuous sync indicator; snapshots
  remain baseline).
- Sharing tenant `backup_jobs`/S3 shipper trait as the CP path (wrong schema,
  hard fence, delete-only/plain-HTTP behavior).
- Claiming zero RPO/RTO or mandatory S3 before qualification.

## 7. Implementation risk and prerequisites

1. **Cluster identity/trust missing in code.** E14 must implement
   `cluster_identity`, `cluster_epoch`/`cp_instance_id`,
   `trusted_cp_instances`, agent refusal rules, and offline
   `adopt --new-instance` with a promotion journal before promotion is
   demonstrable.
2. **Checkpoint-safe capture is correctness-critical.** Retained WAL segments
   or commit-ordered change log must be crash/checkpoint/backpressure tested; a
   naive file tailer is rejected.
3. **Key custody.** Recovery key separate from `/etc/chv/encryption.key`,
   never in bundle/S3; losing either fails closed.
4. **Split brain.** Passive never serves/writes; promotion requires recorded
   fence confirmation, epoch bump, new instance id, signed trust update; equal
   epoch/different instance must fail closed on agents.
5. **S3 optionality.** Separate state/metrics/alerts and RustFS tests; plain
   HTTP refused; `required` switch must not change artifact format.
6. **Truthful UI.** `in_sync` only after durable ack; CP restart resets to
   `syncing`; S3 failure not shown as peer failure.
7. **High-risk change.** Implementation PRs require disclosure and linked
   verification evidence (lifecycle authority, mTLS/authz, migration, data
   loss).

## 8. Qualification summary

Normative gates are in ADR-051 and the replication contract: local-only;
deterministic peer selection; snapshot bundle integrity (DB + key + certs +
identity); continuous commit-ordered replication with durable ack/restart;
crash/checkpoint/schema migration; offline peer/backpressure/retention;
split-brain refusal; restore/promotion with epoch/trust and no VM recreation;
RustFS optional/required S3; WebUI truthfulness (all states); CP-outage VM/network
continuity; exact evidence record under
`docs/evidence/cluster-1.0/E14-control-plane-replication.md`.

No capability claim may be made until the evidence exists and is reviewed.
