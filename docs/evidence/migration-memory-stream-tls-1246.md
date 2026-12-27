# Migration memory-stream native TLS (#1246 / ADR-056 L3b)

**Status:** implementation evidence plus a live nested-KVM/packet-capture
qualification attempt — **not qualified / blocked**. The live attempt recorded
in
[`migration-memory-stream-tls-qualification-1246.md`](migration-memory-stream-tls-qualification-1246.md)
observed that pinned Cloud Hypervisor v53.0 with its production-default seccomp
policy kills the migration worker (`SIGSYS`, syscall 2 `open`) while loading
per-migration TLS files, before any TLS handshake. That violates ADR-056 §12
assumption 7 and blocks production-default qualification. Diagnostic runs with
`--seccomp false` exercised the TLS data paths, packet capture, guest canary,
mismatched-CA failure, rotation isolation, cleanup/orphan sweep, and `unix:`
regression; see the linked qualification evidence for exact commands, results,
and remaining gaps. Issue #1246 remains **open**; no encrypted-migration claim
is made.
**Issue:** #1246 (Wave 4 lane L3b)
**Authority:** [ADR-056](../specs/adr/056-migration-memory-stream-tls.md),
[`chv-live-migration-v1`](../specs/contracts/chv-live-migration-v1.md),
[`live-migration-spec.md`](../specs/component/live-migration-spec.md),
[`live-migration-cluster-spec.md`](../specs/cluster/live-migration-cluster-spec.md)

## 1. Explicit non-claims

This document does **not** claim:

- encrypted-migration qualification, production readiness, or support-table
  qualification for `tcp:` migration memory streams (production-default
  qualification is blocked by the Cloud Hypervisor v53 default-seccomp defect
  recorded in the linked qualification evidence);
- that Cloud Hypervisor v53's pinned runtime TLS behavior, VMM seccomp access
  to `tls_dir`, handshake-failure source restoration, or cipher/TLS-version
  policy in ADR-056 §12 were verified under production-default settings against
  a live nested-KVM VMM (diagnostic `--seccomp false` observations and
  remaining gaps are in the linked qualification evidence);
- production-default packet-capture qualification that the migration port range
  (`49152–49200`) carries only TLS records and no plaintext guest memory
  (diagnostic `--seccomp false` captures are recorded in the linked evidence);
- full CP-orchestrated live qualification of the `shared_storage_memory` and
  `local_precopy` `tcp:` paths (the linked evidence is adapter-level and records
  the exact `local_precopy` simulation);
- production-default qualification of mismatched-CA handshake failure,
  generation rotation during an in-flight transfer, or orphan sweep behavior on
  a live host (diagnostic/adapter-level runs and automated coverage are in the
  linked evidence);
- D-CL7 network-isolation proof, E09 qualification, or any change to `unix:`
  same-node migration, the stord disk-migration mTLS channel, or existing
  `allow_insecure_*` stord disk-token flags;
- a database-level global unique index/constraint on issued certificate
  serials (CP issuance checks/transactions enforce no-reuse; a schema-level
  constraint remains an explicit follow-up and is not implemented in L3b).

Unit, integration, wire-shape, store-atomicity, and contract tests are present
and listed below, but passing tests alone are **not** qualification.

## 2. Implemented behavior

- **Configuration and identities.** `ControlPlaneMigrationConfig` (`[migration]`)
  has optional all-or-nothing `ca_cert_path`/`ca_key_path`. Control-plane
  startup validates readability, PEM shape, `CA=true`, cert/key match, and
  separation from the node CA (certificate and key). Both unset means `tcp:`
  preflight/migration refuses `MIGRATION_TLS_MATERIAL_MISSING`. The node and
  migration trust domains are separate; only the control plane holds the
  migration CA issuer key.
- **Agent-local CSR issuance and CP-enforced serial uniqueness.** Agents
  generate migration client/server keypairs locally and submit only CSRs plus
  `migration_advertise_addr` during enrollment/rotation. The CP binds the CSR
  template to the authenticated node id, ignores CSR-requested SAN/EKU/CA/
  constraint fields, fixes EKUs/CN/DNS SAN, requires a canonical unicast IPv4
  advertise address inside `[migration] network_cidr` that matches the reported
  address, and issues a server leaf with that exact IP SAN. Private keys never
  reach the CP, journals, inventory, logs, CSR payloads, or proto responses.
  Because revocation is keyed by serial alone, the CP prevents reusing any
  previously issued or currently revoked certificate serial across all nodes
  and kinds. Serial minting rejects all issued history and the live revocation
  cache, regenerates on collision, and enrollment/rotation transactions re-check
  the issued serial table and roll back serials, credential, issued public
  metadata history, and audit outbox together on any conflict. This uniqueness
  is enforced by CP issuance checks and transactions, not by a new schema
  migration or DB-level unique index (a DB-level global unique index remains an
  explicit follow-up, not implemented in L3b). The CP persists append-only
  public issued identity metadata (`node_migration_tls_issued:<node_id>` in
  `system_settings`: fingerprints, serials, validity windows, server IP SANs —
  no keys/PEM/CSR bodies). Address changes require migration identity rotation.
- **Agent generation carrier.** `MigrationTlsInventory.generation = 14` (and
  persisted public metadata `generation`) reports the committed identity
  generation directory carrying the migration files. Inspection validates the
  generation identifier and binds reported metadata to the exact generation.
  Preflight requires a non-empty safe generation (missing
  `MIGRATION_TLS_MATERIAL_MISSING`; unsafe `MIGRATION_TLS_MATERIAL_INVALID`), so
  a rotation between CP issuance and inventory refresh may still pass with the
  prior still-valid generation, while mixed, tampered, unissued, or revoked
  material fails closed.
- **Materialization.** Per ADR-056 §3, agents materialize confined
  `{runtime_dir}/migration-tls/<vm_id>/<migration_id>/<role>/` directories
  (`0700`, regular files `0600`, `O_NOFOLLOW|O_CREAT|O_EXCL`, atomic staging/
  fsync/rename, canonical-root confinement, trust/SAN/expiry validation):
  source has `ca-cert.pem`, `client-cert.pem`, `client-key.pem`; destination
  has `ca-cert.pem`, `server-cert.pem`, `server-key.pem`. Snapshot reads
  validate the exact role file set, regular-file identity (rejecting symlinks
  and hardlinks with `nlink != 1`), mode/ownership, CA constraints, and role
  binding; unknown URL schemes fail closed. Failed publish/staging removes the
  partial directory and exposes no final snapshot; replay revalidates exact
  contents and owning generation. The source validates and materializes before
  persisting `migration_intent`; the destination does so before standby
  `vm.create`/receive. Snapshots are independent copies unaffected by identity
  rotation and prior-generation pruning. Cleanup occurs only after definitive
  worker termination, with the spawned receive worker owning destination
  snapshot cleanup after its in-flight CH call returns; ambiguous outcomes
  retain the snapshot. Bounded non-destructive startup orphan sweeping is wired
  into core-managed, core-native, and legacy startup. TLS failure logs in
  runtime/process paths carry redacted `migration_id`/`operation_id` and
  role/stage/peer/classification without PEM or private keys.
- **CP preflight and refusal ordering.** Before the CP journals a migration row
  or `migration_intent`, preflight checks both nodes' capability token
  (`live-migration.memory-stream-tls`), fresh public material metadata,
  configured CP migration CA, certificate validity/expiry horizon, CA
  fingerprint/trust, serial issuance/no-reuse/revocation, exact
  public-field match against one issued identity for the node, and the D-CL7
  endpoint/CIDR proof. Both shared-storage and `local_precopy` `tcp:` paths are
  covered; legacy `local_precopy` performs read-only admission preflight,
  dispatch recheck, and TLS config injection. Typed refusals
  (`MIGRATION_TLS_UNSUPPORTED`, `MIGRATION_TLS_MATERIAL_MISSING`,
  `MIGRATION_TLS_MATERIAL_INVALID`, `MIGRATION_TLS_MATERIAL_EXPIRED`,
  `MIGRATION_TLS_TRUST_MISMATCH`) are terminal, do not persist a migration row,
  are not retried by the reaper, and are consistent across
  `TERMINAL_MIGRATION_REFUSALS`, the store/refusal registry, and runtime
  mapping. `unix:` migration is unchanged and carries no migration TLS
  material or `tls_dir`; `unix:` local `precopy` dispatch remains supported.
- **Runtime wire payloads, handshake semantics, and diagnostics.** For `tcp:`
  only, the CH adapter requires validated materialized `tls_dir`, rejects
  missing/invalid `tls_dir` and `unix:`+`tls_dir` before any CH HTTP call, and
  emits exact payloads: `send-migration` carries `destination_url`, `tls_dir`,
  `downtime_ms`, `timeout_s`, `timeout_strategy`, `connections` in stable
  order; `receive-migration` carries `receiver_url`, `tls_dir`; `unix:` omits
  `tls_dir`. Runtime CH error classification inspects source chain/
  config-validation stage rather than only `MigratableError::Tls`, logs
  role/stage/peer/classification without PEM or keys, and maps source
  `MIGRATION_TLS_HANDSHAKE_FAILED` only with observed source-running proof
  (`vm.counters` HTTP 200 after the failed send; non-zero VMM exit or
  HTTP-only TLS diagnostic remains generic). Source handling drains pending
  cancellation, durably rolls back intent with provenance
  `tls_handshake_failed`, persists observed `Running`, retains the source
  snapshot on non-success, and returns the typed failure with no resend;
  persistence/cancellation failure parks `NeedsAttention` with the source fence
  closed and is replay-safe. The destination never claims source-running
  proof: config-validation TLS failures map to typed material invalidity
  before receive start (the destination worker reports its early failure to
  the runtime so readiness does not wait for the timeout when the listener
  never binds); a classified destination runtime handshake failure is
  internal `ChvError::MigrationTlsHandshakeFailed`, parks
  `NeedsAttention`/`MIGRATION_CUTOVER_UNKNOWN` retaining standby and prepared
  tickets, and removes only the destination snapshot after its in-flight
  receive worker returns; generic/unknown post-receive-start failures retain
  the snapshot. No plaintext fallback, fallback retry, or automatic source
  resume on TLS strings exists.
- **PKI tooling and role installer.** `scripts/gen-multi-host-pki.sh` creates a
  fourth independent migration CA in fresh mode and proves separation
  (distinct cert/key material, control-plane leaves do not verify against the
  migration CA). `--refresh-leaves` preserves existing node/CP CAs and adds a
  missing migration CA on legacy PKIs, refuses a partial migration CA pair, and
  validates an existing migration CA pair (key/cert match, `CA:TRUE`,
  unexpired) before reuse, refusing mismatched or non-CA pairs with full-PKI
  rotation guidance. `scripts/install.sh` renders `[migration]` CA paths for
  the control-plane role, refreshes a legacy PKI without rotating the node CA,
  and keeps migration CA keys off agent roles.

## 3. Verification performed

Executed against the implementation worktree:

- Rust targeted tests and checks for `chv-common`, `chv-config`,
  `chv-agent-core`, `chv-agent-runtime-ch`, `chv-controlplane-service`,
  `chv-controlplane-store`, `cellhv-core-executor`, `cellhv-core-types`,
  `cellhv-core-operations`, `cellhv-core-store`, and `cmd/chv-agent`,
  including:
  - exact CH send/receive payload, pre-HTTP refusal, no-retry/no-plaintext,
    migration TLS diagnostic classification, source-running proof gating, and
    typed/redacted config validation failures;
  - materialization permissions/path/no-follow/hardlink/atomic/publish-failure/
    cleanup/rotation/orphan tests, including
    `materialize_publish_failure_removes_staging_directory` and
    `identity_generation_prune_does_not_touch_pinned_migration_tls_snapshot`;
  - CP CA startup validation, metadata redaction, CSR binding/template
    replacement, preflight refusal matrix, issued-metadata exact binding,
    prior still-valid generation support, required safe generation carrier,
    shared/local-precopy admission ordering, and mandatory dispatch TLS
    injection;
  - runtime dispatch-side refusal matrices on both roles, dispatch rechecks
    before intent/standby, destination pre-readiness config-validation refusal
    surfaced as typed `MIGRATION_TLS_MATERIAL_INVALID` without waiting out the
    receiver-ready timeout, multi-connection snapshot isolation across new
    generation, expired-material-after-preflight refusal without resume/retry,
    source handshake durable rollback and persistence-failure fence semantics,
    and destination handshake cleanup-after-worker/park semantics;
  - CP serial-minting collision handling against issued history and the
    revocation cache, store serial conflict/transactional rollback across
    nodes and kinds, and handshake-failed transition preconditions;
  - terminal refusal registry parity, reaper terminal-refusal blocking, and
    orchestration refusal-before-migration-row tests.
- Workspace `cargo fmt --all -- --check`, `cargo check --workspace --all-targets`,
  targeted/full workspace clippy, focused nextest suites (including migration
  and TLS tests), and `make docs-check`.
- `tests/scripts/multi-host-pki-contract.sh` (migration CA generation/separation,
  legacy `--refresh-leaves`, installer legacy-PKI behavior, rendered
  `[migration]` config), `tests/scripts/role-install-config-contract.sh`, and
  `crates/chv-config/tests/role_install_configs.rs`.

Recorded command output and any pre-existing environment failures (for example
`/tmp` world-writable ancestor checks in unrelated tests) are not evidence of
nested-KVM or packet-capture qualification.

## 4. High-risk disclosure

This change is high-risk under `CONTRIBUTING.md` ("High-risk changes"):

- **mTLS / authentication boundary:** adds a new migration CA trust domain,
  agent-local CSR issuance, CP-enforced serial uniqueness (issuance checks and
  transactional conflict rollback, with no new DB migration/unique index),
  issued public identity metadata binding, generation carrier validation,
  serial/revocation validation, and runtime mTLS materialization; node and
  migration CAs are validated as separate.
- **VM lifecycle / migration data path:** gates `tcp:` send/receive migration,
  persists no migration row on preflight refusal, modifies admission/dispatch
  ordering, materializes per-migration secrets, and changes handshake-failure
  source-running classification with durable source intent rollback/fence and
  destination classified-only worker-owned snapshot cleanup without adding
  plaintext fallback or automatic resume.
- **Privilege/permission model:** writes mode `0700`/`0600` confined runtime
  snapshots, validates no-follow/hardlink/mode/ownership on reads, and
  unlinks/cleans them after workers terminate; keeps private keys on agents and
  the migration CA key on the control plane.
- **Isolation:** does not weaken D-CL7; TLS is additive and isolation remains
  mandatory.
- **Schema/data safety:** L3b adds no database migration or schema change.
  Serial conflicts roll back enrollment/rotation transactions atomically, and
  CP issuance checks reject previously issued/revoked serials (a DB-level global
  unique index remains an explicit follow-up/non-claim).

## 5. Remaining qualification work (why #1246 stays open)

Per ADR-056 §11, qualification requires live nested-KVM runs covering both
`shared_storage_memory` and `local_precopy` `tcp:` paths, including packet
capture at a point where plaintext guest memory would be visible absent TLS
(showing TLS records and no plaintext guest canary), preflight refusal before
journaling/`migration_intent`, mismatched-CA handshake failure leaving the
source `Running`/resumable with attributable logs, generation rotation
isolation, confinement/cleanup/orphan behavior, and `unix:` unchanged behavior.
Until that evidence is recorded and reviewed, keep #1246 open and make no
encrypted-migration or support-table claim. The linked live qualification
evidence records adapter-level diagnostic and automated results, but does not
close #1246: production-default qualification remains blocked by the Cloud
Hypervisor v53 default-seccomp `SIGSYS` defect, and several ADR-056 §12
assumptions remain automated-only or unverified.
