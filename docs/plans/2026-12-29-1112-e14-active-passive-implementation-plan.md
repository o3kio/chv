# E14 active-passive control-plane replication bounded implementation plan (`#1112`)

**Status:** bounded implementation plan (2026-12-29), Wave 9 Lane L9. Planning
and documentation only. This document implements, qualifies, enables, or claims
nothing: no production code, proto/generated Rust, migration, capability token,
issue state, or release status is changed. Implementation work beginning with
work item 1 requires this plan to be reviewed and separately scheduled, and the
E14 dependency gates recorded in the
[E14 epic](epics/cluster-1.0/E14-control-plane-replication.md) must be cleared
before code starts.

**Baseline:** `origin/main@a34553a4` (`Merge pull request #1332 from
o3kio/evidence/1213-iso-media-boot-order-requal-wave8d`). Migration heads at
this baseline are Core `0020_iso_media_boot_order_operations.sql` under
`crates/cellhv-core-store/migrations/` and CP
`0116_vm_iso_media_boot_order.sql` under
`cmd/chv-controlplane/migrations/`. No migration slot is taken or reserved by
this plan.

**Authoritative inputs:** [ADR-051](../specs/adr/051-active-passive-control-plane-replication.md)
(active-passive control-plane replication and recovery), the
[control-plane replication spec](../specs/cluster/control-plane-replication-spec.md),
[`chv-control-plane-replication-v1`](../specs/contracts/chv-control-plane-replication-v1.md),
the [E14 epic](epics/cluster-1.0/E14-control-plane-replication.md),
[ADR-030](../specs/adr/030-cluster-topology-and-control-plane-availability.md)
(cluster identity, epoch, and agent trust), and
[D-CL5/D-CL10](2026-12-08-cluster-canonical-decisions.md). This plan follows
the Wave 9 Lane L9 migration, validation, and non-claim rules without claiming
that the Wave 9 wave plan is part of this branch baseline. The operator
runbook's proposed E14 commands remain proposals in the
[control-plane DR runbook](../runbooks/control-plane-dr.md).

Release truth is unchanged: stable `v0.3.0`, candidate `v0.4.0-rc.23`, Stage C
window opened 2026-12-18 (earliest close 2027-01-08), `qualified: false`. See
[`docs/release/status.yaml`](../release/status.yaml).

## 1. Scope, outcome, and ordering

**Work item 1 outcome (only after review and separate scheduling):** the
control plane has a durable singleton cluster identity and a stable/unambiguous
authority identity on the wire; agents can durably pin the operator trust key
and trusted control-plane instance, verify signed trust updates, return
node-signed acknowledgements, and refuse untrusted or ambiguous control planes;
and the fenced, idempotent identity-transition prerequisite for
`chv-controlplane adopt --new-instance` is implemented and tested without
claiming bundle restore or production promotion.

Work item 1 is the first bounded slice of the E14 epic's work breakdown. It is
ordered as follows and each sub-item is independently reviewable/testable:

1. `[control_plane_replication]` typed config and default-off gate plus
   fail-closed validation.
2. Durable CP `cluster_identity` (`cluster_id`, `cluster_epoch`, `created_at`,
   `cp_instance_id`, diagnostic-only `cp_boot_id`) and additive CP→agent
   authority carriage.
3. Agent durable trust state (`trusted_cp_instances`, minimum accepted epoch,
   pinned operator key fingerprint), enrollment bootstrap, and fail-closed
   dispatch enforcement.
4. Offline operator trust artifact sign/apply/node-ack contracts and CLI
   plumbing.
5. `chv-controlplane adopt --new-instance` prerequisite: explicit fence
   confirmation, offline local instance-lock refusal, atomic epoch increment
   and new instance mint, durable promotion journal record, canonical unsigned
   trust payload emission, trust-ack recording/validation, and incomplete-
   promotion startup refusal. Bundle selection/decryption/restore and the full
   `--from-bundle` promotion flow remain deferred.
6. Typed errors, audit rows for the item-1 authority mutations/refusals, and
   the tests/evidence matrix in §9.

**Explicitly deferred until separately reviewed/scheduled (not in item 1):**

- replication transport, artifact capture, passive receiver RPCs, peer
  selection, durable peer acknowledgements, retention, and continuous stream
  (`E14` work items 2–4);
- SQLite snapshot scheduler, bundle assembly/encryption, recovery-key
  handling, key hierarchy, and optional S3/RustFS upload (`E14` work items 2
  and 5);
- full fenced restore/promotion (`--from-bundle`, `--recovery-key-file`,
  verified-point selection, decrypt/staged DB+key+CA+cert replacement, start
  and convergence), `snapshot verify`, and cross-host reachable-live-epoch
  detection (`E14` work item 6);
- `GET /v1/control-plane/sync`, `chvctl sync status`, BFF/WebUI sync indicator
  or detail view, metrics/alerts, and any browser inference of `in_sync`
  (`E14` work item 7);
- E14 qualification/evidence and E13 qualification (`E14` work item 8), and
  any automatic failover, leader election, quorum promotion, HA/DR, RPO/RTO,
  or replication capability claim.

**Current truth at baseline (pinned until implementation lands):**

- No E14 implementation exists: no `[control_plane_replication]` config, no
  `cluster_identity` record, no `cluster_epoch`/`cp_instance_id` enforcement,
  no agent `trusted_cp_instances`, no trust CLI, no `adopt` command, no
  replication coordinator/receiver/status endpoint. The synthetic WebUI
  `c-fleet-1` is not an authority.
- CP migration head is `0116_vm_iso_media_boot_order.sql`; Core migration head
  is `0020_iso_media_boot_order_operations.sql`. The replication contract's
  illustrative `0103` migration number is stale and must not be copied.
- The existing pre-migration raw DB backup under `/var/lib/chv/backups/` is
  not a complete recovery bundle and is not changed by this plan.
- The existing CP instance lock (`cmd/chv-controlplane/src/bootstrap/instance_lock.rs`)
  is an advisory local `flock` keyed to the database path. It is useful to
  refuse a local second process, but it is not a cross-host fence or cluster
  authority.
- Agent mTLS-to-CP identity today verifies the TLS leaf CN equals the configured
  `chv-controlplane-client` identity (`crates/chv-agent-core/src/controlplane_identity.rs`);
  it does not verify cluster id, cluster epoch, or control-plane instance id.
  Dispatch request target checks in `agent_server.rs` only verify the asserted
  node id.
- `RequestMeta` in `proto/controlplane/control-plane-node.proto` has fields 1–5
  only; `EnrollmentResponse` ends at field 12 (`migration_tls`). Existing
  CP→agent dispatch metadata is injected through the shared helper in
  `crates/chv-controlplane-service/src/node_client.rs`; existing metadata header
  keys live in `crates/chv-common/src/lib.rs`.
- CP CLI is positional config-path only (`cmd/chv-controlplane/src/main.rs`);
  there is no `clap` subcommand surface or `adopt` command today. `chvctl`
  already uses `clap`; `chv-agent` has no trust subcommand today.
- Existing durable JSON patterns are available: CP `system_settings`
  namespaced JSON documents (`crates/chv-controlplane-store/src/migration_tls_metadata.rs`,
  table created in `cmd/chv-controlplane/migrations/0052_seed_starter_topologies.sql`),
  agent identity generation storage (`cmd/chv-agent/src/identity.rs`), and
  `NodeCache` persistence. No trusted-CP store exists yet.
- `crates/chv-errors/src/lib.rs` has base codes such as `FEATURE_DISABLED` and
  `FAILED_PRECONDITION`, but none of the E14 `CP_PROMOTION_*` codes yet.

## 2. Migration determination (no slot reserved)

**Core migration: not required.** Core store owns VM/volume/network/operation
authority data. CP cluster identity, epoch/instance state, promotion journal,
and agent trust state do not belong in Core schema: CP identity/journal live in
the CP database, agent trust state is node-local durable state, and wire
changes are additive proto fields/metadata. Work item 1 must not touch Core
migrations, `tests/fixtures/immutable-migrations.sha256`, or generated code by
hand.

**CP migration: not proven necessary for work item 1.** The CP already has the
generic `system_settings (key, value, updated_at)` table and an established
precedent for validated namespaced JSON documents without a schema migration
(`migration_tls_metadata.rs`). Work item 1 can persist:

- the singleton `cluster_identity` document under a namespaced
  `system_settings` key; and
- the promotion journal/trust-ack records as validated namespaced JSON
  documents under `system_settings` keys, updated in the same SQLite
  transaction as the identity epoch/instance transition.

The contract's proposed §10 relational tables (`cp_replication_state`,
`cp_replication_artifacts`, `cp_snapshot_bundles`, `cp_promotion_journal`) are
proposed for the full E14 replication/promotion implementation, not required
for item 1. Work item 1 must not create a new CP migration and does not reserve
a Core or CP migration slot. If implementation evidence later proves a relational
table constraint/index is necessary (for example for the full Wave 5 promotion
journal), that must stop and return for explicit reservation using the
then-current next free CP slot after review; this plan does not name or claim
a slot. Do not copy the contract's stale `0103` into any future migration.

## 3. Canonical data model and compatibility rules

### 3.1 CP cluster identity

Persist one singleton `cluster_identity` JSON document (schema versioned,
strictly parsed, canonical field names):

```text
schema_version: 1
cluster_id: opaque stable id, "cl-" + lowercase UUIDv7 (time-ordered; never
            derived from hostname, CA, node id, or the synthetic c-fleet-1)
cluster_epoch: u64 >= 1, monotonic; starts at 1 and increments only on adopt
created_at: RFC 3339 UTC install timestamp
cp_instance_id: lowercase hyphenated UUID, minted once at first initialization
                and replaced only by adopt --new-instance
```

`cp_boot_id` is generated in memory per CP process start (UUID) and is
diagnostic only; it is never persisted as authority, never used for trust
decisions, and never compared by agents. Initialization occurs once after CP
migrations and before listeners/workers serve requests, using an atomic
SQLite transaction: absent document is inserted, existing document is parsed
and validated, and malformed/partial/conflicting documents fail startup closed
rather than being overwritten or regenerated. Epoch overflow or invalid
formats are refused. `cluster_identity` is control-plane metadata, not a
replication feature: creating it with the gate off adds no worker, status
claim, API, or replication behavior; single-host runtime behavior remains
unchanged.

### 3.2 Additive CP→agent authority carriage

- Add fields 13–15 to `EnrollmentResponse` in
  `proto/controlplane/control-plane-node.proto` (additive, field numbering per
  ADR-014): `cluster_id`, `cluster_epoch`, `cp_instance_id`. Older agents
  ignore them; absent/empty values from an old CP mean "no identity supplied".
- Carry CP→agent authority on every dispatch with additive gRPC metadata
  headers (keys defined once in `crates/chv-common/src/lib.rs`, alongside the
  existing metadata constants): `x-chv-cluster-id`, `x-chv-cluster-epoch`
  (canonical decimal u64), and `x-chv-cp-instance-id`. Inject them centrally
  from the CP's startup `ControlPlaneAuthority` into every `NodeClient` dispatch
  path (unary and streaming), including image/stream RPCs, so a new dispatch
  path cannot omit them. Do not overload `[ha]`/`[backup]` or existing
  per-node credential headers. `RequestMeta` may remain unchanged in item 1;
  metadata plus enrollment fields is the minimal additive carrier and keeps
  the interceptor able to reject before handler side effects. `cp_boot_id` is
  not sent as authority.

### 3.3 Agent durable trust state and pinned key

Agent trust state is one local JSON document (schema versioned), e.g.
`{runtime_dir}/trusted-cp-instances.json`, mode `0600`, regular file owned by
the service user, written with owner-only temp file + `fsync` + atomic rename
+ directory `fsync` (same durability discipline as identity files). It
contains:

```text
schema_version: 1
cluster_id: current trusted cluster id
min_accepted_epoch: u64 >= 1 (minimum accepted cluster_epoch)
trusted_cp_instances: array of UUIDs; item 1 enrollment/update writes exactly
                       one active instance (the signed artifact mints one); a
                       malformed/ambiguous set fails closed
pinned_trust_key_sha256: lower-case hex SHA-256 of the operator trust public
                         key bytes pinned on this node
last_promotion_id: optional promotion id last applied
applied_at: RFC 3339 UTC last update timestamp
```

The operator trust public key is provisioned out of band as a root-owned regular
file at the contract's proposed path `/etc/chv/trust-signing.pub` (no symlink,
not group/world-writable; the library/CLI accepts an injected path for tests).
The private key stays offline with the operator and must never enter the CP
database, bundles, S3, passive peer, logs, or argv. The agent pins the key's
SHA-256 fingerprint in its trust state; if the file is later missing, malformed,
symlink/replaced with a different fingerprint, trust verification fails closed.

Enrollment behavior and compatibility:

- A new agent enrolling with a new CP that returns identity fields writes the
  initial trust state (single `cp_instance_id`, current `cluster_epoch`, cluster
  id) only when the pinned trust key file is present and valid; the key
  fingerprint is persisted in the same durable state. The CP never supplies
  or replaces the trust key.
- When the key file is absent at enrollment, enrollment remains in legacy
  mode (no trust state is written) and the agent logs a clear warning that
  authority trust enforcement is unavailable; default-off/single-host
  installations keep working unchanged. A later explicit operator
  `chv-agent trust apply` may establish trust state (no trust-on-first-use from
  the CP).
- Existing enrolled agents have no trust state after binary upgrade. They
  continue legacy mTLS-CN behavior until the operator provisions the pinned key
  and applies a signed trust artifact locally; once trust state exists, it is
  enforced on every request and is never silently downgraded. If the agent
  `[control_plane_replication]` gate is explicitly enabled, an enrolled agent
  with missing/corrupt trust state fails closed at startup rather than silently
  running unenforced. Corrupt/unreadable present trust state always fails
  closed.
- The running agent reloads the durable trust state when the file changes
  (fingerprint/metadata check, fail closed on reload error) so a `trust apply`
  on a live node takes effect without dropping running VMs; no in-memory
  trust override exists.

### 3.4 Enforcement rules (agent-side)

Extend the agent's `ControlPlaneIdentity` path/interceptor, after existing
mTLS CN verification and before any RPC handler side effect:

1. If no durable trust state exists (legacy/no-key path), keep existing mTLS-CN
   behavior (not an enforcement claim; surfaced as unconfigured).
2. If trust state exists, require all three authority metadata headers; absent,
   duplicate, malformed, or unexpected values fail closed with a fixed
   non-secret rejection message.
3. Require `cluster_id` equals the stored cluster id. A different `cluster_id`
   requires explicit per-node adoption and is refused by default; item 1 does
   not silently rebind trust to another cluster (cluster migration/re-adoption
   UX is separately reviewed).
4. `cp_instance_id` must be in `trusted_cp_instances`.
5. Refuse any `cluster_epoch` lower than `min_accepted_epoch` for the same
   cluster.
6. Fail closed on equal epoch with a different `cp_instance_id` (ambiguous
   authority; never break the tie), and reject malformed/overflow epochs.
7. Existing mTLS CN and per-node credential checks remain in force; certificate
   revocation is not a data-plane fence and is never described as one.

### 3.5 Signed trust artifact and node acknowledgement

Shared canonical types/serialization (one implementation shared by CP/agent/
`chvctl`, no parallel spellings) carry:

- **Trust payload** fields from contract §9.2: `schema_version`,
  `cluster_id`, `previous_epoch`, `new_epoch`, `new_cp_instance_id`,
  `promotion_id`, `created_at`, and `digest` (SHA-256 of the canonical payload
  body excluding `digest`). Canonical serialization is deterministic and golden-
  tested. `new_epoch` must equal `previous_epoch + 1` for an adopt mint.
- **Signed trust artifact:** payload plus Ed25519 signature over the canonical
  payload bytes and key fingerprint/algorithm metadata. Signature verification
  uses only the agent's pinned key fingerprint. The Ed25519 primitive may be
  added through the workspace's existing crypto-provider direction (e.g.
  direct `ring` dependency already in the graph via rustls, aligned with
  `deny.toml` and license checks); no dependency is added by this planning
  change.
- **Node-signed ack:** same payload digest and `promotion_id`, `node_id`,
  applied epoch/instance, `applied_at`, plus a signature by the node's enrolled
  identity key and the node's current client certificate material so the CP can
  verify the chain, active/issued non-revoked serial, and payload signature
  without a new key store or schema. Ack files never contain private keys or
  secrets.

Trust apply rules: verify pinned signature, schema, cluster match, and strict
epoch monotonicity (`new_epoch > current min_accepted_epoch`; equal/lower or
conflicting promotion id/digest rejected as `CP_PROMOTION_EPOCH_CONFLICT`);
idempotent re-application of the same promotion/digest reproduces the same
state/ack without lowering anything; atomically persist updated trust state
(and record last promotion/applied timestamp) then emit a durable node-signed
ack at `--ack-out`. If ack output fails after state persistence, rerunning
apply is idempotent. The private operator key is never read from CP config/DB
or sent to agents.

## 4. Work item 1 bounded surface

| Area | Files/crates expected to change | Item-1 deliverable |
|---|---|---|
| Config/gate | `crates/chv-config/src/lib.rs` | Add shared typed `ControlPlaneReplicationConfig` + S3 config matching contract §3 defaults (`enabled=false`, `peer_node_id=""`, snapshot interval 900, retention 96, `in_sync_max_age_seconds=30`, peer storage path, recovery key file, S3 disabled/required false/endpoint/bucket/prefix/region/path_style/credential_ref) to CP and agent configs as consumed. Validation fail-closed: top-level off means no claim/schedule; S3 enabled requires top-level enabled and TLS (HTTPS refused plain HTTP); S3 required requires S3 enabled; peer path absolute/outside runtime/tmp/no traversal/no symlink; no reuse of `[ha]`/`[backup]`; legacy authority mode refuses enabled replication gate like existing cluster gates. Defaults and dependency validation tests updated (`cluster_feature_gates_default_off`). No workers/status emitters added. |
| CP identity store | `crates/chv-controlplane-store/src/**` (new validated namespaced JSON module, exported through store lib) | Persist/validate singleton `cluster_identity` in existing `system_settings` (no migration); transactional initialization/read-modify-write helpers; strict schema/ULID/UUID/epoch/created_at validation; typed store errors; no secret material. Promote journal/ack JSON documents use the same validated `system_settings` mechanism. |
| CP bootstrap/authority | `cmd/chv-controlplane/src/bootstrap.rs`, `main.rs`, service runtime/container/types | Initialize/load identity once at startup before listeners/workers; generate in-memory `cp_boot_id`; refuse malformed/conflicting identity and incomplete promotion journal (`CP_PROMOTION_TRUST_INCOMPLETE`) before serving; construct `ControlPlaneAuthority`; pass into enrollment and dispatch metadata injection. No replication role/workers added. |
| CP→agent wire | `proto/controlplane/control-plane-node.proto` (regenerate via `cargo build --workspace`; do not hand-edit `gen/rust/`), `crates/chv-common/src/lib.rs`, `crates/chv-controlplane-service/src/enrollment.rs`, `node_client.rs` | Add `EnrollmentResponse` fields 13–15 and shared authority metadata constants; inject headers centrally on every `NodeClient` dispatch including streaming; preserve old-agent wire compatibility. No `RequestMeta` field change required in item 1. |
| Agent trust store/enforcement | `crates/chv-agent-core/src/**` (new trust-state module, `controlplane_identity.rs`, `agent_server.rs`), `cmd/chv-agent/src/main.rs`, `identity.rs` | Durable trust-state read/validate/atomic write, pinned-key validation/fingerprint, reload-on-change; enrollment initial state after identity commit; dispatch interceptor enforcement rules; fail-closed status/messages without leaking trust set; no new agent listener. |
| Trust/sign/apply/ack CLI | `cmd/chvctl/src/**` (`trust sign` offline), `cmd/chv-agent/src/main.rs` (`trust apply`), shared trust artifact crate/module; `cmd/chv-controlplane/src/main.rs` (`adopt`) | `chvctl trust sign --key-file <path> --in <payload> --out <signed>` offline (no network/BFF); `chv-agent trust apply --file <signed> --ack-out <path>` local verify/persist/ack; shared canonical digest/signature/verifier tests. Key files validated as regular/no-symlink/owner-only where applicable; secrets never logged or put in argv. Existing `chvctl` contract surface untouched unless adding a documented offline command group. |
| Adopt prerequisite | `cmd/chv-controlplane/src/main.rs`, `bootstrap/instance_lock.rs` (shared lock helper), `crates/chv-controlplane-service/src/**`, store promotion journal helper | Add `chv-controlplane adopt` subcommand surface with strict argument validation. Item 1 offline `--new-instance --config <path> --fence-confirmed --trust-update-out <path>` requires gate enabled (otherwise `FEATURE_DISABLED`), explicit `--fence-confirmed` (otherwise `CP_PROMOTION_FENCE_REQUIRED`), acquires the existing local instance lock and refuses if a local CP owns it, reads existing identity, atomically increments epoch/mints new UUID/records journal/audit row, and emits the canonical unsigned trust payload. Idempotent retry of an incomplete same-promotion transition re-emits its payload; conflicting epoch/promotion fails `CP_PROMOTION_EPOCH_CONFLICT`. `--record-trust-acks --config <path> --ack-dir <dir>` verifies node-signed acks against enrolled non-removed nodes, records them in the journal, refuses missing/live-node exclusions with `CP_PROMOTION_TRUST_INCOMPLETE`, and is idempotent. `--from-bundle`/`--recovery-key-file` restore/promotion paths are explicitly refused as not implemented in item 1 (typed unimplemented refusal) and no `snapshot verify` command is added. |
| Errors/audit | `crates/chv-errors/src/lib.rs`, CP audit usage | Add/map contract promotion codes `CP_PROMOTION_FENCE_REQUIRED`, `CP_PROMOTION_EPOCH_CONFLICT`, `CP_PROMOTION_TRUST_INCOMPLETE` with HTTP/gRPC classes per contract §11; audit identity initialization where appropriate, fence-confirmed promotion transition, ack recording, and refusal reasons without secrets. Existing `FEATURE_DISABLED`/`FAILED_PRECONDITION` mappings preserved. |

### 4.1 Bounded adopt/startup semantics (not a promotion claim)

Item 1 does **not** restore bundles, replace active DB/key/certs, select
verified points, decrypt, or advertise production promotion. It establishes
the durable authority handoff substrate that later work item 6 will call:

- The new identity transition is offline-only against the configured local
  database and is gated by `[control_plane_replication].enabled = true` and
  explicit operator fence confirmation; it records that confirmation in the
  promotion journal/audit. The local instance lock only prevents a local
  concurrent CP process; it cannot observe a remote old active host.
- The promotion journal record is keyed by `promotion_id` and contains base
  epoch, target epoch, new instance id, fence confirmation, trust-update digest,
  per-node ack state, state, audit id, and timestamps. Identity update + journal
  write are one SQLite transaction so a crash cannot leave epoch/instance
  advanced without the journal (or vice versa). Retrying the same incomplete
  transition re-emits the canonical payload; a different promotion/epoch
  request conflicts.
- CP startup checks the durable journal/ack state before serving and refuses
  with `CP_PROMOTION_TRUST_INCOMPLETE` while a promotion lacks every required
  enrolled non-removed agent acknowledgement. An offline agent must apply the
  signed artifact locally (`chv-agent trust apply`) and provide its ack, or
  already be explicitly tombstoned/removed in the restored DB; excluding a live
  node is refused. No automatic exclusion or split-brain resolution is added.
- `--record-trust-acks` validates the node certificate/serial/revocation and
  node signature, matches `promotion_id`/digest/epoch/instance, and records
  acks idempotently; it does not start the CP or perform a restore. Full
  restore/serving integration, `--from-bundle` semantics, and runbook command
  updates remain work item 6.

No new CP/agent API, BFF route, metric, alert, WebUI string, capability token,
or docs claim is added by work item 1. The feature gate stays default `false`;
no screen or document may advertise replication, failover, HA, DR, or
promotion as available.

## 5. Failure modes, fencing, and compatibility

| Scenario | Required behavior in item 1 |
|---|---|
| Gate disabled/default | No replication/snapshot/S3 claim or worker; identity metadata remains inert; `adopt` refuses `FEATURE_DISABLED`; existing single-host behavior unchanged. |
| Old CP/old agent rolling upgrade | Upgrade CP first: it adds identity metadata fields/headers that old agents ignore. New agents without trust state stay legacy mTLS-CN until pinned key + explicit signed trust apply; once trust state exists, enforcement is strict. Old agents remain unenforced and are disclosed as a qualification gap, not claimed protected. |
| Missing/invalid CP authority on enforcing agent | Reject before handler side effects with fixed non-secret status; do not fall back to mTLS-only. CP surfaces backend refusal truthfully. |
| Untrusted instance or lower epoch | Agent rejects; no VM/lifecycle mutation. Same cluster lower epoch is never accepted. |
| Equal epoch, different instance | Fail closed/ambiguous authority rejected; never choose one or "latest wins". |
| Different cluster id | Rejected by default; requires explicit per-node adoption flow (not silently performed in item 1). |
| Duplicate/corrupt trust state/key file | Present malformed/corrupt state or symlink/wrong-fingerprint key fails closed; never silently trust-on-first-use or reset trust. |
| Duplicate/copied CP DB with same identity | Agents cannot distinguish identical `(cluster_id, epoch, cp_instance_id)` copies; item 1 relies on explicit operator fencing and the adopt/trust flow, never starts two active CPs, and does not claim split-brain detection. Certificate revocation is not a data-plane fence. |
| Adoption without fence / live local CP | Refused (`CP_PROMOTION_FENCE_REQUIRED` or local lock refusal) before identity change; fence confirmation recorded in journal/audit. Remote old active host fencing is an operator assertion, not remotely verified. |
| Incomplete trust acks/offline live node | CP start refuses `CP_PROMOTION_TRUST_INCOMPLETE`; `--record-trust-acks` refuses live-node exclusion; `restore_required`-style retry does not bypass missing acks. |
| Crash during identity/journal transition | SQLite transaction preserves all-or-nothing; retry same promotion idempotently re-emits payload; conflicting retry fails closed. |
| Old/unsupported proto peer | Additive fields/metadata ignored by older agents; new enforcing agent checks required headers after rollout. No fallback to plaintext/second auth channel. |
| Rollback | Disable `[control_plane_replication]`/stop new behavior and revert binary; leave `cluster_identity`, journal, trust state, and artifacts intact for inspection (no automatic deletion), use signed update to move trust if needed, never hand-edit live DB/trust files; no migration rollback needed because no migration is added. |

## 6. Rollout and rollback sequencing

1. Implement/review item 1 with gate default off and no capability claim.
2. In a later deployment sequence, provision the operator trust public key on
   agents and upgrade CP before agents; old agents ignore additive fields.
3. New enrollments with the pinned key write initial trust state at enrollment.
   Existing agents require explicit operator `chv-agent trust apply` with an
   offline-signed trust payload; no trust-on-first-use. Only after every agent
   is trusted/verified may a later replication/promotion slice rely on
   enforcement.
4. Enable `[control_plane_replication]` only after later reviewed slices and
   E14 qualification; rollback by disabling the gate/reverting binary, retaining
   durable state/artifacts for inspection, and using signed trust artifacts for
   any future authority correction.

## 7. Interfaces and proto impact summary

- `crates/chv-config`: `ControlPlaneReplicationConfig`,
  `ControlPlaneReplicationS3Config`, validation and default-off tests.
- `crates/chv-errors`: promotion error codes/mappings (§11 contract).
- `crates/chv-common`: authority metadata key constants; shared canonical
  identity/trust types or module boundary.
- `proto/controlplane/control-plane-node.proto`: additive
  `EnrollmentResponse` fields 13–15; regenerate via workspace build only.
- CP store/service/bootstrap/CLI: identity singleton, authority injection,
  promotion journal JSON/acks, `adopt` prerequisite CLI, startup gate.
- Agent core/CLI: trust store, pinned key, interceptor enforcement,
  `trust apply`.
- `chvctl`: offline `trust sign`; `chvctl sync status` remains deferred.
- No Core schema/proto migration; no CP migration; no WebUI/BFF/metrics/alerts
  until deferred slices.

## 8. Tests, validation gates, and review

**Targeted tests during implementation (unit/integration, first pass):**

- Config default-off for CP/agent, S3 dependency/TLS validation, peer path
  confinement/symlink refusal, legacy authority refusal, no reuse of
  `[ha]`/`[backup]`.
- Identity singleton initialization/idempotent restart/malformed-conflict
  refusal, `cp_boot_id` per-process diagnostic only, epoch overflow refusal,
  atomic identity+journal transaction and retry idempotency.
- Proto additive compatibility and metadata injection coverage on every CP
  dispatch helper including streaming; mTLS CN still checked; enforcing agent
  refuses missing/duplicate/malformed metadata.
- Trust state enrollment bootstrap, no key -> legacy warning/no trust state,
  atomic fsync+rename crash/partial-file tests, live reload on apply, pinned key
  fingerprint/symlink/ownership failures, malformed state fail-closed.
- Enforcement matrix: trusted accept; untrusted/lower epoch/equal-epoch
  different instance/different cluster reject; closure of VMs untouched; old
  agent ignore compatibility.
- Trust artifact canonical golden vector, Ed25519 sign/verify/tamper/wrong-key,
  epoch strict monotonic/idempotent/conflict, node-signed ack verify chain/
  serial/revocation, duplicate acks, removed/tombstoned vs live-node exclusion.
- Adopt prerequisite: gate-off/fence/local-lock/restore-flag refusals, epoch+1/
  new UUID/journal/audit/payload digest, incomplete-promotion startup refusal,
  `--record-trust-acks` idempotence, no active path/bundle mutation.
- Rollback/regression: default gate off leaves existing tests/fixtures
  unchanged; no Core/CP migration files or pinned hashes edited.

**Repository validation ladder:** targeted `cargo check -p <package>`,
`cargo test -p <package>`, `cargo clippy -p <package> --all-targets -- -D
warnings`; proto changes require `cargo build --workspace` regeneration and
`buf` checks where available; full required gates before declaration:
`cargo nextest run --workspace --no-fail-fast`,
`cargo test --workspace --doc`, workspace clippy/build, `cargo fmt --all`;
migration immutability/repository tests (confirming no new migration file/pin
edit); docs link checks (`python3 -B scripts/check-docs-links.py` / `make
docs-check`). High-risk change disclosure and linked verification evidence are
mandatory per `CONTRIBUTING.md` (lifecycle authority, mTLS/authz, migration-
adjacent identity/data protection). Run an independent read-only review loop,
fix findings, and re-review to `NO FINDINGS`. Commits are signed and use
`Refs #1112` only (never a closing keyword); no issue/PR/release status edits
from this plan.

## 9. Explicit non-claims

- This document is planning only; it changes no code, proto/generated Rust,
  migration, capability advertisement/enablement, issue state, or release
  status.
- It does not implement or claim replication transport, passive receiver,
  snapshot/bundle encryption/exchange, S3 upload, continuous streaming, peer
  acknowledgement, fenced bundle restore/promotion, `snapshot verify`, or
  WebUI/BFF sync status; those remain deferred and unqualified.
- It does not claim E14/E13 qualification, automatic failover, leader election,
  quorum promotion, HA, DR, zero RPO/RTO, or production recovery capability.
  Running VMs continuing during a control-plane outage is the existing ADR-006
  behavior, not an E14 claim.
- It does not claim cross-host split-brain detection or remote fencing; same-
  identity copied databases require explicit operator fencing, and certificate
  revocation is not a data-plane fence.
- It reserves no migration slot and copies no stale illustrative migration
  number; any future proven schema need requires explicit review and the
  then-current next free slot.
- `#1112`, `#1050`, `#1193`, `#1244`, and other tracking issues are not closed
  or retired by this plan.
