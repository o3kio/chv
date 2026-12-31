# ADR-056 — Native TLS for the Cloud Hypervisor Migration Memory Stream

## Status

**Accepted — 2026-12-26. Implemented fail-closed for `tcp:` migration;
unqualified.** Drafted for issue
[#1246](https://github.com/o3kio/chv/issues/1246) (Wave 4 lane L3a) as the
design gate and implemented in L3b (#1246). This ADR amends
[ADR-033](033-live-migration-shared-storage.md) and the
[`chv-live-migration-v1`](../contracts/chv-live-migration-v1.md) /
[`live-migration-cluster-spec`](../cluster/live-migration-cluster-spec.md)
contracts. The implementation status below is **not** a qualification or
capability claim: Wave 6 live nested-KVM qualification recorded that the pinned
Cloud Hypervisor v53.0 binary, under the production launch shape and default
seccomp, kills the `migration-worker` thread while loading migration TLS
material
([`migration-memory-stream-tls-qualification-1246.md`](../../evidence/migration-memory-stream-tls-qualification-1246.md)).
Wave 7 L1a assessed a fix but did not move the pin or claim qualification
([`migration-tls-seccomp-fix-feasibility-1246.md`](../../evidence/migration-tls-seccomp-fix-feasibility-1246.md));
issue #1246 remains open. The currently pinned v53.0 binary is also affected
by two reviewed post-requalification upstream advisories:
`GHSA-3r3x-6hgg-2m38` (affected `<= v54.0`, patched `v53.1`/`v54.1`) and
`GHSA-v7p5-939x-236r` / `CVE-2026-149223` (affected `<= v54.1`, patched
`v55.0`/`v54.2`). This supersedes the 2026-10-03 v53.0 leg 06 statement that no
advisory affected v53.0; that historical evidence file is preserved unchanged.
The tree now requires native TLS for every `tcp:` memory stream and has no
plaintext fallback; `unix:` same-node migration is unchanged.

Relationship to existing decisions:

- **Extends** [ADR-033](033-live-migration-shared-storage.md). ADR-033 owns
  shared-storage cutover, leases, phases, and failure rules; this ADR replaces
  only its plaintext-transport premise for `tcp:` memory streams while keeping
  D-CL7 network isolation mandatory.
- **Consumes** [ADR-029](029-multi-host-dispatch.md) for node dispatch mTLS and
  the multi-host PKI separation, but does **not** reuse the node CA or the
  node client/server identities for the migration memory stream.
- **Consumes** the qualified Cloud Hypervisor v53.0 pin
  ([CH reference](../ops/cloud-hypervisor-reference.md)). No Cloud Hypervisor
  version other than v53.0 is claimed for `tls_dir`; v54.2 is assessed only as
  an unqualified candidate in
  [`migration-tls-seccomp-fix-feasibility-1246.md`](../../evidence/migration-tls-seccomp-fix-feasibility-1246.md).
- **Amends** #871's "encrypted migration" non-goal at the design level: TCP
  memory-stream encryption is now in scope. The stord disk-migration channel is
  unchanged (it already uses mTLS).
- **Does not amend** ADR-004, ADR-011, ADR-012, ADR-021, ADR-028, or ADR-029's
  control-plane dispatch trust domain.

## Context

### 1. Why the memory stream needs encryption (pre-L3b baseline)

Before L3b, Cloud Hypervisor's `vm.send-migration` / `vm.receive-migration`
memory stream ran plaintext on the migration network (`49152–49200` port pool;
contract §8.2; cluster spec §10). The security control was D-CL7: an exclusive
migration VLAN or a dedicated operator WireGuard/IPsec tunnel. That design was
written against CH v43, which had no TLS migration support. The implemented
tree now requires native mTLS for every `tcp:` stream; this section records
the problem context.

Guest memory contains secrets (keys, credentials, tenant data). Encryption in
transit must not rely on correct VLAN or tunnel configuration alone. The
current qualified pin, **v53.0**, supports native mutual TLS for TCP migration
through `tls_dir` on both `SendMigrationData` and `ReceiveMigrationData`.

### 2. Cloud Hypervisor v53.0 `tls_dir` contract

Verified against the pinned v53.0 tree (`vm-migration/src/tls.rs`,
`vmm/src/api/mod.rs`, `vmm/src/migration/transport.rs`,
`docs/live_migration.md`) and the installed v53.0 binary. Implementation
follows this contract, but live nested-KVM qualification must still verify the
runtime assumptions listed in §12.

- **Send (source):** the request body is
  `{"destination_url":"tcp:<host>:<port>","tls_dir":"<path>", ...tuning...}`.
  The required role files are `ca-cert.pem`, `client-cert.pem`,
  `client-key.pem`.
- **Receive (destination):** the request body is
  `{"receiver_url":"tcp:<host>:<port>","tls_dir":"<path>"}`. The required role
  files are `ca-cert.pem`, `server-cert.pem`, `server-key.pem`.
- The client verifies the destination certificate chain against
  `ca-cert.pem` **and** verifies the certificate SAN against the host in the
  TCP URL (`tcp_address_to_server_name`: IPv4/hostname or bracketed IPv6). It
  presents `client-cert.pem`/`client-key.pem`.
- The server presents `server-cert.pem`/`server-key.pem` and uses
  `WebPkiClientVerifier` with the roots in `ca-cert.pem`; it requires a client
  certificate that chains to that CA. v53 does **not** pin the client's
  node id/CN at the TLS layer.
- CH validates that `tls_dir` is a directory and that the role-required files
  exist, are regular, and are readable; extra files in the directory are
  ignored. TLS applies only to `tcp:` URLs; CH rejects `tls_dir` combined with
  `unix:`. The stricter requirement to materialize **exactly** the
  role-required files with no extra or unused-role files is a CHV snapshot rule
  in §3, not a CH v53 `validate_tls_dir` rule.
- All CH migration connections for one request (the transfer connection,
  additional `connections` connections, and fault/data connections as
  applicable) use the same `tls_dir` configuration. No connection may fall
  back to plaintext.
- CH's runtime TLS error shape in v53 is `MigratableError::Tls(TlsError)`
  (handshake stall/no progress is `TlsError::HandshakeError`), but that inner
  `Tls` error is carried as a source inside an `anyhow::Error` wrapped by
  `MigratableError::MigrateSend` / `MigrateReceive`, then by API
  `ApiError::VmSendMigration` / `VmReceiveMigration`. `tls_dir` configuration
  validation errors occur earlier at the config/validation stage
  (`VmSendMigrationData::validate` / `VmReceiveMigrationData::validate`,
  producing `Vm*MigrationConfigError::ValidationError` wrapped by
  `MigrateSend`/`MigrateReceive` with config-validation context and with no
  inner `MigratableError::Tls`, and likewise surfaced through API
  `ApiError::VmSendMigration` / `VmReceiveMigration`), not as a runtime
  handshake `Tls` variant. The
  CHV adapter MUST inspect the error source chain and validation/config stage
  rather than matching only a top-level `MigratableError::Tls` variant, and
  MUST add attributable migration-side classification because CH's generic API
  error surface does not distinguish CA mismatch, name mismatch, expired cert,
  and peer rejection (the same gap recorded as #402 for the stord migration
  listener).

### 3. Why not reuse the node identity or the stord identity

The existing node identity (`{runtime_dir}/identity/<generation>/`, issued by
the node CA during enrollment/rotation) is for ADR-029 dispatch mTLS. The
stord migration channel has its own mTLS loader and certificate set. Neither
is a safe fit for the VMM memory stream:

- The node CA signs every node's dispatch identities and also verifies node
  client certificates to the control plane. Reusing it would make a single
  compromised node CA key or node leaf usable across control-plane dispatch and
  guest-memory transport.
- The node server certificate's IP SAN is derived from `agent_advertise_addr`,
  not the migration `advertise_address`. A node whose migration address changes
  would require rotating the dispatch identity or would fail CH's hostname
  check.
- The node CA's trust anchor is held by the control plane and is checked for
  separation from the CP server CA; the migration endpoint is a different
  protocol and role with different EKUs and SANs.

A **dedicated migration CA trust domain** with its own leaf identities avoids
cross-protocol trust, gives a minimal blast radius, and keeps the migration
server identity bound to the migration address rather than the management
address.

## Decision

### 1. Scope

Applies to every Cloud Hypervisor memory migration initiated by CHV whose URL
is `tcp:` — shared-storage `shared_storage_memory` migration and the
pause-first `local_precopy` path alike:

- Every `vm.send-migration` and `vm.receive-migration` for a `tcp:` URL MUST
  carry a role-correct, agent-materialized `tls_dir`.
- There is **no unencrypted fallback for `tcp:`**: missing, malformed, expired,
  mismatched, unreadable, or unavailable TLS material MUST fail closed before
  any memory transfer. The adapter MUST NOT omit `tls_dir` to make a `tcp:`
  migration succeed.
- `unix:` URLs (same-node migration) are unchanged: no `tls_dir` is passed and
  CH rejects combining `tls_dir` with `unix:`; no migration TLS material is
  required for a `unix:` migration.
- The stord disk-migration channel is unchanged (already mTLS; ADR-012 /
  component disk-migration spec). This ADR does not change its certificates,
  protocol, or configuration.
- `connections`/timeout tuning (#1247) and post-copy are unchanged/out of
  scope. All connections opened by a migration use the same TLS material.

### 2. Trust domain and issuance

**Decision: a dedicated migration CA trust domain, separate from the node CA,
CP server CA, CP client CA, and stord trust configuration.**

- **CA source/provisioning:** the operator generates the migration CA with
  repository PKI tooling (L3b extends `scripts/gen-multi-host-pki.sh` or
  equivalent; this ADR does not change tooling) or supplies an existing
  dedicated CA, and places its certificate and key only on the control plane.
  Agents receive only the public CA certificate in their issued migration
  identity. No node holds the migration CA issuer key.
- The control plane owns the migration CA issuer key. New CP config fields are
  additive under `[migration]`:

  | Field | Meaning |
  |---|---|
  | `ca_cert_path` | PEM certificate of the migration CA (public trust anchor). |
  | `ca_key_path` | PEM private key of the migration CA (CP-only; never on a node or in a journal). |

  Both fields are all-or-nothing and optional as a pair. Setting exactly one,
  an unreadable/malformed file, a non-CA certificate, or a key that does not
  match the certificate is a **startup error** (fail-closed, mirroring the
  stord loader). Both unset is valid for deployments that do not use `tcp:`
  migration but means every TCP migration preflight refuses
  `MIGRATION_TLS_MATERIAL_MISSING`. Startup
  MUST reject a migration CA that is the same certificate/key as the node CA
  (`[tls]` issuer) or whose key matches it.

- **Agent-local keys, CP-signed certificates.** The agent generates the
  migration client keypair and migration server keypair locally in its identity
  generation and sends CSRs to the CP during enrollment and rotation. Private
  keys never leave the agent, are never returned by the CP, and are never
  written to control-plane state, journals, audit rows, metrics, or logs.
  The CP signs the CSRs with the migration CA and returns only the public
  certificate chain and CA certificate. This intentionally differs from the
  existing node-identity enrollment response (which returns CP-generated node
  private keys); migration identity issuance is CSR-based so the migration
  private keys are never exposed to the control plane.

- **Identities and constraints:**
  - Client leaf: EKU `clientAuth`; CN and DNS SAN = the node id; unique serial.
  - Server leaf: EKU `serverAuth`; CN and DNS SAN = the node id; **IP SAN
    containing the node's exact `[migration] advertise_address`** (the IPv4
    literal CH will pass as the destination host). No wildcard SAN.
  - The CSR supplies only the public key and proof of possession. The CP
    validates each CSR and issues a fixed template bound to the authenticated
    enrollment/rotation node: it ignores any CSR-requested SAN/EKU/basic
    constraints rather than copying them, binds the request to the
    authenticated node, and rejects a node id mismatch.
    `migration_advertise_addr` MUST be the node's
    reported migration address (not management/public), MUST be inside the CP's
    configured `[migration] network_cidr` when set, and is the only IP SAN the
    CP places on the server leaf. Required EKUs/SANs are set by the CP template;
    unique client/server serials are recorded for revocation and preflight. A
    node changing `[migration] advertise_address` MUST rotate its migration
    server identity; until it does, preflight refuses
    `MIGRATION_TLS_TRUST_MISMATCH` because the server IP SAN does not match the
    advertised address.
  - The migration CA is single active root in v1. `ca-cert.pem` in a
    materialized directory contains that trust anchor. The agent trusts this CA
    for the peer certificate; the CP records issued migration serials and
    enforces revocation.
  - **Serial uniqueness and issued-metadata binding (implemented).**
    Because revocation is keyed by serial alone, the control plane prevents
    reusing any previously issued or currently revoked certificate serial
    across all nodes and certificate kinds: serial selection rejects issued
    history and the live revocation cache (retrying collisions), and the atomic
    enrollment/rotation transaction's issuance checks reject any conflicting
    serial and roll back all writes. Serial uniqueness is therefore enforced by
    CP issuance checks and transactions; L3b adds no schema migration or
    DB-level global unique index (a DB-level constraint/index over
    `node_certificate_issued_serials(serial)` remains an explicit follow-up,
    not implemented). The same transaction records issued serials and the
    append-only public issued-identity metadata
    (`node_migration_tls_issued:<node_id>` in `system_settings`, containing
    fingerprints, serials, validity windows, and server IP SANs — no keys, PEM,
    or CSR bodies).
  - **Agent generation carrier (implemented).** Inventory reports the
    committed identity generation directory that carries the migration files
    via additive `MigrationTlsInventory.generation = 14` (and persisted metadata
    carries the same public field). Preflight requires a non-empty safe
    generation (`MIGRATION_TLS_MATERIAL_MISSING` if absent,
    `MIGRATION_TLS_MATERIAL_INVALID` if unsafe) and exact public-field equality
    against one issued identity for that node. Prior still-valid issued
    generations therefore pass while a generation between commit and inventory
    refresh, but mixed, tampered, unissued, or revoked material fails closed.

- **Configuration/identity binding:** the migration identity is stored in the
  existing generation-based identity layout under
  `{runtime_dir}/identity/<generation>/` as agent-owned private material
  (directories `0700`, files `0600`), with atomic generation publication via
  `identity/current` and previous-generation retention like node identities.
  Migration files use distinct names that do not collide with node identity
  files: `migration-client.crt`, `migration-client.key`,
  `migration-server.crt`, `migration-server.key`, `migration-ca.crt`.
  On startup/rotation the agent validates key/cert matches, chain, EKUs, SANs,
  and CA fingerprint before publishing the generation. No migration path puts
  PEM, private keys, or CSR bodies in a CP journal, `operations.correlation_id`,
  proto inventory, metrics, or logs.

### 3. Materialization contract (`tls_dir`)

The agent materializes a **confined, immutable, per-migration snapshot** from
one committed identity generation. The CP never supplies filesystem paths and
never handles migration private keys.

- **Root and naming:** under the agent/node runtime state root, scoped per VM:
  `{runtime_dir}/migration-tls/<vm_id>/<migration_id>/<role>/`, where `<role>`
  is `source` or `destination`. `vm_id` and `migration_id` are validated as
  single safe path components (no `/`, `..`, NUL, or empty) and the resolved
  path MUST remain beneath the canonical `{runtime_dir}/migration-tls` root;
  symlinks and traversal are rejected. Nothing is materialized under `/tmp`,
  `/etc`, a VM data volume, or an operator-supplied path.
- **Contents:** exactly the role-required files:
  - source: `ca-cert.pem`, `client-cert.pem`, `client-key.pem`;
  - destination: `ca-cert.pem`, `server-cert.pem`, `server-key.pem`.

  Do not place the unused role's key/cert in the directory. Files are regular
  files, no symlinks/hardlinks, created with `O_NOFOLLOW|O_CREAT|O_EXCL`,
  keys/certs `0600`, directories `0700`, owned by the agent runtime user (the
  VMM runs as that user; verify in L3b). Snapshot reads validate the exact role
  file set, regular-file identity (rejecting symlinks and hardlinks with
  `nlink != 1`), mode/ownership, and canonical confinement without following
  paths. No file content is logged.
- **Atomic publish:** copy from the committed identity generation into a
  sibling staging directory on the same filesystem (`0700`), write with
  explicit modes, fsync files and directory, validate the complete role file
  set, parse/check key/cert/CA/trust/SANs/expiry, then rename to the final
  path. A partial, failed-publish, or invalid staging directory is removed and
  never handed to CH. A replay for the same migration/role may reuse an
  existing final directory only after revalidating its exact contents and
  generation against the current committed identity; otherwise it fails closed.
- **When materialized:** after admission and immediately before side effects:
  the source agent validates identity and materializes its source snapshot
  **before** persisting `migration_intent`; the destination agent validates
  and materializes its destination snapshot **before** standby `vm.create` /
  `receive-migration`. Failure at either point is a typed preflight/dispatch
  refusal before `migration_intent`, never a mid-transfer failure, and any
  staging/partial directory is removed.
- **Snapshot isolation and lifetime:** the directory is an independent copy of
  one identity generation, not a symlink or hardlink to the live generation,
  so rotation or prior-generation pruning cannot change it. Keep it until every
  CH connection/worker for that role has terminated:
  - pre-send refusal/rollback: remove after confirming no CH request started
    (or after failed receiver/sender cleanup); once a destination receive
    worker exists it owns snapshot cleanup and deletes only after that
    in-flight CH call returns (clean decision sent before spawn readiness or
    pre-send unwind; an undecided sender drop fails closed to retention);
  - completed send/receive: remove after the CH call/worker has returned and
    the VMM no longer needs the directory (source only on clean `Ok(())`
    terminal success);
  - post-send failure / unknown / `NeedsAttention`: retain while a transfer or
    VMM may still reference it; remove only after cancellation/stop/VM cleanup
    or successful terminal cleanup. Exception (implemented): a destination
    classified runtime TLS handshake failure
    (`ChvError::MigrationTlsHandshakeFailed`, destination-only, never
    source-running proof) may remove the destination snapshot after its
    in-flight receive worker returns while the record still parks
    `NeedsAttention`/`MIGRATION_CUTOVER_UNKNOWN` and retains standby/tickets;
    generic post-receive-start errors and unproven outcomes retain the snapshot;
  - crash/startup: an orphan sweep removes only directories not referenced by
    a non-terminal migration and not referenced by a live VMM; ambiguous
    directories are retained and logged, never blindly deleted. Cleanup
    failures are bounded and surfaced without secret contents.

### 4. Rotation

- **Leaf/identity rotation:** migration identity rotation piggybacks the
  existing certificate rotation RPC/generation commit. The agent generates new
  migration keypairs/CSRs, submits them with its rotation request (carrying its
  current `migration_advertise_addr`), and atomically publishes a new identity
  generation after validating the CP-signed certificates. The previous
  generation remains retained as last-known-good under the existing identity
  retention rules. Each migration attempt is pinned at preflight/materialization
  to one generation snapshot.
- **In-flight vs new handshakes:** rotation MUST NOT mutate or delete any
  materialized per-migration snapshot. An in-flight migration continues to use
  its pinned snapshot for all existing/late-created connections; rotation
  affects only new migration preflight/materialization/new handshakes. A new
  attempt whose preflight falls between generation commit and inventory refresh
  may still use the prior still-valid generation; both generations are valid
  until expiry/revocation, and the serial is audited.
- **Validity horizon:** preflight refuses expired or not-yet-valid leaf/CA
  material (`MIGRATION_TLS_MATERIAL_EXPIRED`). In addition, the leaf and CA MUST
  remain valid through the resolved migration transfer deadline plus a bounded
  skew/grace; preflight refuses insufficient remaining validity rather than
  risking a late additional connection failing the handshake mid-transfer.
- **CA rotation:** v1 has one active migration CA and does not support online
  mixed-CA migration handshakes. CA rotation is an explicit operator ceremony:
  quiesce/no in-flight memory migrations, issue new CA, reissue node migration
  identities, update the CP trust anchor, then resume. During the transition,
  mismatched CA fingerprints fail `MIGRATION_TLS_TRUST_MISMATCH` at preflight
  and would fail the TLS handshake at runtime; there is no plaintext fallback.
- **Revocation/compromise:** control-plane revocation of a migration serial
  refuses new preflight with `MIGRATION_TLS_TRUST_MISMATCH` (or
  `MIGRATION_TLS_MATERIAL_INVALID` for an invalid chain/key) before journaling.
  CH v53 does not consult a CRL during handshake; revocation prevents new
  attempts only. For an already in-flight migration, the operator cancels it
  and/or restores network-isolation/fencing; the existing post-send ambiguity
  rules still forbid source resume. No source resume is introduced by rotation
  or revocation.

### 5. Mandatory preflight and refusal codes

Preflight is read-only, side-effect-free, and completes before the CP journals
a migration row / before `migration_intent` is persisted. It evaluates **both**
nodes from fresh observations (inventory freshness and recheck rules in the
contract) plus the CP's configured migration CA/capability. It validates:

1. both source and destination agents advertise
   `live-migration.memory-stream-tls` and support CH v53 TLS (feature/token
   absence is `MIGRATION_TLS_UNSUPPORTED`);
2. both agents report valid migration identity/material metadata: a non-empty
   safe agent generation is present and every public field exactly matches one
   identity the CP issued to that node (append-only issued metadata), CA
   fingerprint equals the CP migration CA and equals each other, serials
   correspond to issued certificates that do not collide with previously
   issued or revoked serials and are non-revoked, required
   EKUs/SANs are present, destination server IP SAN equals the destination's
   `[migration] advertise_address`, and client/server key material is loaded by
   the agent;
3. both reported leaf/CA validity windows cover now (with bounded clock skew)
   and the resolved transfer deadline; expired/not-yet-valid/insufficient
   validity is `MIGRATION_TLS_MATERIAL_EXPIRED`;
4. raw/on-disk material was present and well-formed at the agent; missing
   material is `MIGRATION_TLS_MATERIAL_MISSING`, malformed/unreadable/key
   mismatch/wrong EKU/SAN/permissions/path-confinement is
   `MIGRATION_TLS_MATERIAL_INVALID`;
5. trust/identity mismatches (CA fingerprint mismatch, unissued/revoked serial,
   node id mismatch, server IP SAN vs advertised address mismatch,
   `migration_tls_ca_sha256` mismatch) are
   `MIGRATION_TLS_TRUST_MISMATCH`;
6. if the resolved migration URL is `tcp:`, TLS is required; if the URL is
   `unix:`, TLS fields are absent and no material check is required.

New terminal preflight refusal codes (additive to contract §5.1; the reaper
MUST NOT retry them):

| Code | Condition |
|---|---|
| `MIGRATION_TLS_UNSUPPORTED` | CP/agent lacks the TLS feature or the source/destination node does not advertise `live-migration.memory-stream-tls` for a `tcp:` migration, or requests `stream_security` other than `TLS_REQUIRED`. |
| `MIGRATION_TLS_MATERIAL_MISSING` | Migration CA config, enrollment/rotation migration identity, required `tls_dir` file/report field (including missing agent generation), or material on either node is absent/unprovisioned. |
| `MIGRATION_TLS_MATERIAL_INVALID` | Material is malformed/unreadable, not regular/confined, has unsafe permissions/symlink/hardlink, key/cert mismatch, wrong EKU/SAN, malformed CA, malformed issued-metadata history, invalid/unsafe generation identifier, materialization failure, or the on-disk directory cannot be validated. |
| `MIGRATION_TLS_MATERIAL_EXPIRED` | Leaf or CA is expired/not yet valid at admission (outside bounded clock skew) or lacks the required validity horizon. |
| `MIGRATION_TLS_TRUST_MISMATCH` | CA fingerprint differs between CP/nodes or between source and destination; leaf does not chain to the CP migration CA; serial is unissued/revoked; node identity or server IP SAN does not match the expected node/`migration.advertise_address`; requested CA fingerprint mismatch. |

Dispatch-time revalidation is mandatory defense-in-depth: the destination agent
validates/materializes before standby create/receive; the source agent
validates/materializes before persisting `migration_intent` and before
`send-migration`. A failure at this point MUST still be a typed refusal before
`migration_intent` is persisted and MUST NOT omit TLS or proceed to CH; the
CP preflight path refuses before journaling a migration row, and if CP
admission state was already journaled the operation rolls back before send
with no destination writer. Preflight and agent dispatch revalidation use the
same `ChvError::Precondition { code, reason }` mapping as existing §5.1 codes.

### 6. Fault behavior, handshake failures, and observability

- **No plaintext fallback:** the CH adapter MUST reject a `tcp:` send/receive
  with a missing/invalid materialized `tls_dir` before any HTTP call, and MUST
  reject a `unix:` request carrying `tls_dir`. CH defaults to plaintext when
  `tls_dir` is omitted; CHV must never rely on that default for `tcp:`.
- **Runtime handshake failure:** if material changes after preflight (TOCTOU,
  e.g. a destination snapshot replaced with a certificate from a different CA),
  the TLS handshake fails before memory is sent. The source VM MUST remain
  `Running`/resumable: the CH v53 sender performs `send_migration_socket` /
  `TlsStream::new_client` before `send_config`, `start_migration`, and any
  pause; live qualification MUST verify on the pinned binary that a handshake
  failure restores the source to owned/running state and produces a definite
  pre-cutover failure. The destination receiver fails its accept/handshake and
  cleans up. The operation rolls back pre-send with a typed runtime code
  `MIGRATION_TLS_HANDSHAKE_FAILED` mapped as
  `ChvError::Precondition { code, reason }` (contract §5.2) only when observed
  source-running proof is present (`vm.counters` HTTP 200 proof after the
  failed send; non-zero VMM exit or HTTP-only TLS diagnostics stay ambiguous);
  otherwise the existing ambiguous/no-source-resume rules apply. The source
  MUST NOT be auto-resumed merely because the error string mentions TLS.
  - **Implemented source semantics:** a typed source handshake failure requires
    the observed running proof, drains pending cancellation, durably rolls back
    source intent with provenance `tls_handshake_failed`/intent clearance,
    persists observed `Running`, retains the source snapshot for non-success
    inspection, and returns the typed failure with no resend. Persistence or
    cancellation-drain failure parks `NeedsAttention`/ambiguous with the source
    fence closed and is replay-safe.
  - **Implemented destination semantics:** the destination has no
    source-running proof and never maps its failure to the source-proof
    precondition. Config-validation TLS failures map to the typed material
    invalidity refusal before receive start; a classified runtime handshake
    failure surfaces as internal destination-only
    `ChvError::MigrationTlsHandshakeFailed`. After receive start the record
    parks `NeedsAttention`/`MIGRATION_CUTOVER_UNKNOWN` retaining standby and
    prepared tickets; the worker may remove only the destination snapshot
    after its in-flight receive returns for that classified handshake failure,
    while every generic/unknown post-receive-start failure retains the
    snapshot.
- **Attributable logs (compare #402):** both source and destination MUST log
  handshake/TLS failures with `migration_id`/`operation_id`, `vm_id`, `role`,
  peer address/port, stage (`tls_handshake`/`tls_config`), and an attributable
  classification where CH v53 exposes it (unknown CA / name mismatch /
  certificate expired / peer rejected / handshake stall / malformed material).
  If CH's generic error cannot distinguish a reason, the log MUST at least
  record role/stage/peer and the bounded sanitized CH error/VMM stderr
  watermark; it MUST NOT claim a cause it cannot prove and MUST NOT log PEM,
  keys, or full request bodies containing sensitive data. No plaintext retry,
  no silent downgrade, and no new metric name beyond the canonical D-CL12
  migration metrics; refusal counts use the existing
  `chv_migration_preflight_refusal_total{code}` labels.

### 7. Network isolation (D-CL7) remains mandatory

TLS is an additional confidentiality/authentication layer, **not** a
replacement for network isolation. D-CL7 remains unconditional:

- `[migration] network_cidr` unset refuses every shared migration; source and
  destination `[migration] advertise_address` must be inside the configured
  segment, distinct, and not management endpoints; the receiver binds exactly
  the advertised address; the destination URL remains
  `tcp://<advertise_address>:<receiver_port>`.
- No `transport.security` toggle, no insecure override, no "TLS means the
  network can be shared" exception. A non-isolated migration network is still
  `MIGRATION_NETWORK_UNISOLATED` before journaling. The existing
  development-only `[migration] allow_insecure_unauthenticated` (CP/stord) and
  `allow_insecure_migration_dispatch` (agent) flags govern only the stord
  per-volume authorization token; they MUST NOT disable, bypass, or downgrade
  memory-stream TLS.
- A TLS migration is still confined to the migration VLAN or operator tunnel;
  qualification must prove both isolation and TLS encryption.

### 8. Additive proto and config carriers

All proto changes are additive with generated numbering; do not hand-edit
`gen/rust`. No BFF/CLI/UI transport toggle is added — TLS is mandatory for
`tcp:` and cannot be disabled.

**`proto/controlplane/control-plane-node.proto`:**

| Message/enum | Additive field/value | Purpose |
|---|---|---|
| `ServiceVersions.feature_capabilities` (field 7, existing repeated string) | token `live-migration.memory-stream-tls` | Agent capability; CP MUST require it on both nodes for any `tcp:` migration. |
| `MigrationConfig` (tags 1–13 used) | `MigrationStreamSecurity stream_security = 14;` | `MIGRATION_STREAM_SECURITY_UNSPECIFIED = 0` (pre-field/legacy; new CP never emits for `tcp:`; new agent refuses `tcp:` unless `TLS_REQUIRED`; `unix:` may omit), `MIGRATION_STREAM_SECURITY_TLS_REQUIRED = 1`. No plaintext enum value. |
| `MigrationConfig` | `string migration_tls_ca_sha256 = 15;` | Public SHA-256 fingerprint of the CP migration CA expected by this migration; required when `stream_security = TLS_REQUIRED`; agent checks local material matches. No secrets. |
| `NodeInventory` (tags 1–19 used) | `MigrationTlsInventory migration_tls = 20;` | Public metadata of the agent's current migration identity/material for CP preflight; never contains private keys/PEM/CSR bodies. |
| new enum `MigrationTlsState` | `UNSPECIFIED=0`, `READY=1`, `MISSING=2`, `INVALID=3`, `EXPIRED=4`, `NOT_YET_VALID=5` | Agent-observed local material state. |
| new message `MigrationTlsInventory` | `state=1`, `ca_certificate_sha256=2`, `ca_not_before_unix_ms=3`, `ca_not_after_unix_ms=4`, `client_certificate_serial=5`, `client_certificate_sha256=6`, `client_not_before_unix_ms=7`, `client_not_after_unix_ms=8`, `server_certificate_serial=9`, `server_certificate_sha256=10`, `server_not_before_unix_ms=11`, `server_not_after_unix_ms=12`, `repeated string server_ip_sans=13`, `string generation=14` (agent identity generation directory name; required for `READY` material in preflight) | Public certificate metadata for preflight validation; no private keys, PEM bodies, or CSR bodies. |
| `EnrollmentRequest` (tags 1–3 used) | `MigrationIdentityRequest migration_tls = 4;` | Agent sends migration client/server CSRs + current `migration_advertise_addr`. |
| `RotateNodeCertificateRequest` (tags 1–2 used) | `MigrationIdentityRequest migration_tls = 3;` | Rotation carries fresh CSRs + current `migration_advertise_addr`. |
| new message `MigrationIdentityRequest` | `bytes client_csr_pem=1`, `bytes server_csr_pem=2`, `string migration_advertise_addr=3` | CSR/public data only; no private keys. |
| `EnrollmentResponse` (tags 1–11 used) | `MigrationTlsIdentity migration_tls = 12;` | CP-signed public migration certs + CA. |
| `RotateNodeCertificateResponse` (tags 1–10 used) | `MigrationTlsIdentity migration_tls = 11;` | Rotated public migration certs + CA. |
| new message `MigrationTlsIdentity` | `bytes ca_certificate_pem=1`, `bytes client_certificate_pem=2`, `bytes server_certificate_pem=3`, `string client_serial=4`, `string server_serial=5` | Public certificates/serials; no private keys. |

`MigrateVmRequest` needs no new top-level field: `MigrationConfig` is its
field 6 and carries the two additive fields. `MutateVmRequest` adds nothing:
TLS is not an operator option. `ResultMeta.receiver_url` is unchanged.

**Configuration (`chv-config`):**

- CP `ControlPlaneMigrationConfig` (`[migration]`):
  `ca_cert_path: Option<PathBuf>` and `ca_key_path: Option<PathBuf>` (additive,
  all-or-nothing pair; startup validation as in §2; both unset means TCP
  migration preflight refuses `MIGRATION_TLS_MATERIAL_MISSING`).
- Agent `MigrationFeatures` (`[migration]`): no new key; reuse existing
  `advertise_address` for the server cert IP SAN and rotation request. The
  migration identity lives in `{runtime_dir}/identity/<generation>/`, not in
  config files. No new enable/disable key and no insecure fallback switch;
  existing `allow_insecure_migration_dispatch` (agent) and
  `allow_insecure_unauthenticated` (CP/stord) apply only to stord disk-token
  dispatch and have no effect on memory-stream TLS.
- `operations.correlation_id` carries no TLS material, paths, or secrets, and
  no new tuning token is added. Migration rows/preflight reports may record the
  derived public `stream_security`/CA fingerprint/refusal metadata; public
  node metadata and append-only issued-identity history use `system_settings`
  keys `node_migration_tls:<node_id>` and
  `node_migration_tls_issued:<node_id>`, with no secret persistence in CP
  journals. Serial uniqueness is enforced by CP issuance checks and
  transactions (rejecting previously issued and revoked serials); L3b adds no
  schema migration or DB-level global unique index, and a DB-level unique
  index remains an explicit follow-up/non-claim.

### 9. Compatibility and rollout

- The new proto fields and token are additive. Old agents ignore the new
  request/response fields; old CPs ignore the new inventory fields/CSRs.
- A CP that implements ADR-056 MUST refuse a `tcp:` migration before journaling
  unless both nodes advertise `live-migration.memory-stream-tls`
  (`MIGRATION_TLS_UNSUPPORTED`). It MUST NOT send a `tcp:` migration to a
  pre-TLS agent (the old agent would ignore the unknown fields and run
  plaintext). `unix:` same-node migration remains allowed unchanged.
- Upgrade order is control plane first, then agents (ADR-035). During the N-1
  window a new CP may still have pre-TLS agents; those nodes are ineligible
  for `tcp:` migration until upgraded, while `unix:` migrations continue. This
  is a fail-closed rollout cost, not a silent downgrade. Worker-first /
  old-CP + new-agent is refused by the compatibility matrix; a new agent
  refuses `tcp:` with `stream_security` unspecified.
- Migration rows in flight across an upgrade are not resumed by the new
  policy; operators drain/no in-flight migrations during the upgrade window.
  Existing migration rows without a TLS marker are never reinterpreted as TLS
  or plaintext-retroactive; new attempts re-preflight with a new operation id.
- Legacy requests with `MigrationConfig.stream_security` absent remain valid
  for `unix:`; for `tcp:` they fail closed as `MIGRATION_TLS_UNSUPPORTED`.
- A new agent talking to an old CP receives no `migration_tls` in
  enrollment/rotation. It MUST NOT fabricate or reuse expired material: it
  keeps a previously valid migration identity only if still valid, otherwise
  reports `MISSING`, still supports `unix:` migration, and refuses `tcp:`
  migration until the CP is upgraded and issues migration identities.

### 10. Threat model and non-claims

**Claimed when implemented/qualified:** TCP migration data and state are
carried over CH v53 mTLS; a passive observer on the migration network cannot
read guest memory; a destination with a certificate from a different CA than
the source trusts fails the handshake with attributable logs and a
running/resumable source; missing/expired/malformed/trust-mismatched material
is refused before journaling/`migration_intent`; TLS does not weaken D-CL7.
**Current status (2026-12-27):** none of these claims are qualified on the
pinned binary; v53.0 is blocked by the default-seccomp `SIGSYS` in §12
assumption 7 and no pin move has been made.

**Not claimed / out of scope:**

- Protection against a compromised agent, CP, VMM, migration CA key, or host
  OS; guest memory is still plaintext in host/guest memory. No protection from
  malicious cluster node that holds a valid migration CA client cert and can
  reach the destination receiver port: CH v53's client verifier checks CA
  chain only, not the source node id. Dedicated migration CA, per-node unique
  certs, CP preflight identity checks, short lifetimes/revocation before new
  attempts, and mandatory network isolation reduce but do not eliminate this
  residual risk.
- Traffic metadata (source/destination, bytes, timing) remains visible.
- Encryption or changes to the stord disk-migration channel (already mTLS), CP
  dispatch mTLS, or the fabric WireGuard tunnel.
- Online CA rotation with mixed trust anchors, CRL checks inside CH, or
  post-copy.
- Any qualification or production-readiness claim before nested-KVM and
  packet-capture evidence is recorded and reviewed under `docs/evidence/`
  (the implementation in #1246 is fail-closed but unqualified).
- Exact CH cipher/TLS-version policy beyond the pinned v53.0 rustls defaults;
  verify against the pinned binary during qualification.

### 11. Tests and qualification expectations (L3b)

**High-risk disclosure:** L3b is a high-risk change (mTLS/authz and migration
data path). Its implementation PR MUST include the explicit PR disclosure and
linked verification evidence required by `CONTRIBUTING.md` ("High-risk
changes"), and issue #1246 acceptance requires the merged design (this ADR +
contract/spec amendments) before implementation plus nested-KVM qualification
evidence under `docs/evidence/` (for example
`docs/evidence/cluster-1.0/1246-migration-tls/` or an issue-specific evidence
file owned by L3b). Passing unit tests alone is not qualification.

Unit/integration/wire tests (implemented and passing; necessary but not
qualification):

1. Exact CH request bodies: `send-migration` includes `tls_dir` plus the four
   existing tuning keys in stable order; `receive-migration` includes
   `receiver_url` + `tls_dir`; `unix:` omits `tls_dir`; missing/invalid
   `tls_dir` for `tcp:` fails before any CH HTTP call; no plaintext fallback.
   Covered by `receive_migration_sends_exact_tls_and_unix_bodies`,
   `migration_tls_pre_http_refusals`,
   `migration_tls_config_validation_failures_are_typed_and_redacted`, and
   `migration_tls_handshake_mapping_requires_source_running_proof` (which also
   asserts one encrypted send/receive request carrying the role `tls_dir`, no
   retry, and no plaintext fallback).
2. Materialization: exact role file sets, `0700`/`0600`, agent ownership,
   confined path/traversal/symlink/hardlink refusal, atomic publish/no partial
   dir and failed-publish cleanup, key/cert/CA/trust validation, snapshot
   independent of generation rotation/pruning, cleanup/startup orphan sweep
   bounded and non-destructive to active transfers. Covered by
   `chv-agent-core` migration TLS material tests (including
   `materialize_publish_failure_removes_staging_directory`),
   `chv-agent-runtime-ch` startup orphan-sweep tests, and
   `identity_generation_prune_does_not_touch_pinned_migration_tls_snapshot`.
3. Preflight/refusal matrix: one negative test per new §5.1 code on source,
   destination, and CP (missing CA config, missing identity/file, malformed
   PEM, key mismatch, wrong EKU/SAN, unsafe mode, expired/not-yet-valid,
   insufficient validity horizon, CA mismatch/fingerprint mismatch, server
   SAN != advertise, revoked/unissued serial, missing token,
   `stream_security` invalid/absent for tcp, missing/unsafe generation,
   tampered issued metadata); each asserts the typed code, no CP migration
   journal/handoff/destination standby/receiver/intent, and untouched VM.
   `unix:` regression passes without TLS material. Covered by CP
   `preflight_refusal_matrix_covers_capability_material_window_trust_and_revocation`,
   `preflight_fails_closed_when_reported_metadata_differs_from_issued_record`,
   `preflight_supports_prior_still_valid_generation_but_rejects_revoked_or_unissued`,
   `preflight_requires_non_empty_safe_agent_generation`,
   `test_lifecycle_migrate_vm_refuses_tls_preflight_before_journaling`,
   `test_lifecycle_migrate_vm_unix_local_precopy_skips_migration_tls_material`,
   `test_lifecycle_migrate_vm_tcp_without_migration_ca_refuses_missing_material`,
   runtime dispatch-side refusal matrices
   (`source_dispatch_tls_refusal_matrix_is_typed_and_effect_free`,
   `destination_dispatch_tls_refusal_matrix_is_typed_and_effect_free`,
   `migration_without_tls_materializer_fails_closed_on_both_roles`),
   destination pre-readiness config-validation refusal
   (`destination_tls_config_validation_failure_refuses_typed_before_receiver_ready`),
   CP serial-minting collision tests against issued history and the revocation
   cache, and store serial conflict/transactional rollback tests.
4. Dispatch recheck: material changed/removed after inventory; source agent
   refuses before `migration_intent`; destination refuses before standby/receive;
   cleanup removes partial dirs. Covered by
   `source_dispatch_recheck_refuses_removed_or_changed_material_before_intent`,
   `destination_dispatch_recheck_refuses_changed_material_before_standby`, and
   the agent-core failed-publish cleanup test.
5. Rotation: rotate generation while a multi-connection migration is in flight;
   pinned snapshot unaffected and completes; new preflight uses the new
   generation; previous generation prune does not break the snapshot; expired
   material after preflight is handled by runtime failure/no-resume rules.
   Covered by
   `source_inflight_multi_connection_snapshot_is_isolated_from_new_generation`,
   CP prior/still-valid generation preflight tests, identity-prune test, and
   `expired_material_after_preflight_refuses_without_resume_or_retry` (typed
   refusal before intent/send/fence/resume, replay never rematerializes, source
   stays `Running`).
6. Handshake failure: mismatched destination CA (or replaced destination
   material) fails handshake; source VM remains `Running`/resumable (with CH
   v53 probe proof), destination cleans up, logs identify role/stage/peer and
   attributable cause where available, no plaintext retry. Covered by
   `migration_tls_handshake_mapping_requires_source_running_proof`,
   `migration_tls_diagnostic_classification_inspects_source_chain_and_stage`,
   `migration_tls_failure_log_includes_migration_and_operation_ids_without_secrets`,
   `source_tls_handshake_failure_rolls_back_durably_and_stays_resumable`,
   `source_tls_handshake_persistence_failure_keeps_fence_and_is_replay_safe`,
   `destination_tls_handshake_failure_cleans_snapshot_after_worker_but_parks_record`,
   and store `migration_tls_handshake_failed_requires_active_transferring_pre_cutover_record`
   tests. Live CH v53 source restoration remains a qualification item.

Nested-KVM qualification for the required Core-managed `shared_storage_memory`
path and other `#1246` gates (record under `docs/evidence/` with exact CHV
commit, CH v53 hash, topology, and exact pass/fail/gaps; keep #1246 open until
its other shared-storage/D-CL7/security/advisory/provenance/
independent-review/approval gates pass, consistent with cluster spec §14 item
6):

- Core-managed TCP `shared_storage_memory` migration succeeds with TLS on both
  sides; guest memory
  canary intact; packet capture at a point where plaintext would be visible
  absent TLS (inside/decapsulated from the operator tunnel or on the exclusive
  migration segment before encapsulation) shows TLS records and **no plaintext
  guest memory**.
- TCP `local_precopy` (pause-first disk+memory) migration. Per the approved
  2026-12-31 issue #1399 limitation decision
  ([approved disposition](../../plans/2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)),
  Core-managed pause-first `local_precopy` is out of current Core-managed
  qualification scope, and the separate `local_precopy` `tcp:` leg is not a
  prerequisite for Core-managed `shared_storage_memory` qualification, #1246
  closure, or a conditional pin decision. `local_precopy` `tcp:` TLS remains
  explicitly unqualified/blocked and no encrypted-migration claim covers that
  path; shared-storage evidence does not substitute for it. If a future claim
  or Core-managed `local_precopy` path is pursued, it requires its own
  separately recorded nested-KVM qualification leg through the same CH v53
  `tls_dir` path, with the same guest memory canary and packet-capture proof
  showing TLS records and **no plaintext guest memory**, plus preflight
  refusal, mismatched-CA handshake failure with the source running/resumable,
  and attributable logs on that path. Any future Core-managed `local_precopy`
  support or encrypted-migration claim for that path requires a separate
  ADR/security decision and its own separately recorded nested-KVM qualification
  evidence.
- Missing/invalid/expired material refusal before journaling/intent with VM
  untouched; mismatched-CA runtime handshake failure with source running/
  resumable and attributable logs; rotation during in-flight transfer; `unix:`
  same-node unchanged; D-CL7 isolation still enforced (no toggle/downgrade).

### 12. Assumptions requiring live verification against pinned CH v53.0

The implementation is written against these assumptions derived from the
pinned v53.0 source. Nested-KVM/packet-capture qualification MUST verify them
before claiming completion or closing #1246; if any is false, update this
ADR/contract (and fix the implementation) before claiming qualification:

1. `SendMigrationData`/`ReceiveMigrationData` JSON `tls_dir` is accepted by
   the pinned binary with the role-required file names (extra files ignored);
   `tls_dir` with `unix:` is rejected; missing/non-regular/unreadable files are
   rejected; exact validation error text/status and config/validation-vs-TLS
   error stage.
2. Client hostname verification accepts the IPv4 literal destination host
   against the server leaf IP SAN (and rejects wrong/missing IP SAN); DNS SAN
   is not used for the IP destination.
3. The migration CA/leaf algorithm/key format produced by the agent/CP (e.g.
   rcgen 0.14 ECDSA P-256 PKCS#8) and PEM chain layout are accepted by pinned
   CH rustls; certificate chain/CA constraints and EKUs are enforced.
4. On a mismatched CA or peer rejection, CH v53 source handshake fails before
   pause/config transfer and the source VMM returns to owned/Running/resumable
   state; exact destination HTTP error/VMM liveness and stderr diagnostics,
   including the `MigrateSend`/`MigrateReceive` -> `anyhow` source chain and
   config-validation vs runtime-TLS stage; whether #402-style generic error
   masking applies and what attributable classification CHV can log without
   relying on unstable text.
5. All migration connections (main, `connections > 1`, fault/data connections)
   use TLS; no late handshake path bypasses `tls_dir`; `connections` tuning
   interacts safely with TLS handshakes.
6. CH reads/loads TLS material at the times assumed (server config at listener
   setup, client material per connection); snapshot retention through all
   connections/worker termination is sufficient; cleanup before worker exit is
   never performed.
7. **Falsified for pinned CH v53.0 (2026-12-27).** Under the production
   launch shape (`--no-shutdown --api-socket <path>`, default `--seccomp
   true`), v53.0 `migration_thread_rules()` lacks x86_64 `SYS_open`/`SYS_stat`;
   Wave 6 live qualification observed the source `migration-worker` killed by
   `SIGSYS` on syscall 2 (`open`) while loading migration TLS files
   ([blocking evidence](../../evidence/migration-memory-stream-tls-qualification-1246.md)).
   Upstream v54.0+ adds `SYS_open`/`SYS_stat` to `migration_thread_rules()`;
   v54.2 is the leading unqualified candidate and passed limited adapter-level
   production-default shared/local/unix runs, but full #448 D6-(b)
   requalification was not feasible here and **no pin move or qualification has
   occurred** ([feasibility record](../../evidence/migration-tls-seccomp-fix-feasibility-1246.md)).
   Both v54.2 and v55.0 migration rule sets still omit `SYS_restart_syscall`
   (v55.0 deterministically hit `SIGSYS` syscall 219 on a receive worker in the
   freeze/resume rotation scenario; v54.2 did not in three limited shared
   runs). The VMM-runtime-user traversal/read half of this assumption (`0700`
   directories/`0600` files) also remains unverified: the limited live runs
   used a uid 0 VMM.
8. `migration.advertise_address` issuance/rotation ordering: CP signs the
   server CSR IP SAN only from the validated current address; an address change
   forces rotation and preflight refuses mismatch until rotated.
9. `rcgen 0.14` CSR generation on the agent and CSR parsing/signing with the
   migration CA on the CP work with the existing key/cert encoding and no
   private-key return path is needed.
10. Upgrade/compat behavior: old agent receives no `tcp:` migration from new
    CP because the capability token is absent; new agent refuses `tcp:` when
    `stream_security` is absent/unspecified; `unix:` remains unaffected.

## Consequences

### Positive

- TCP guest-memory migration gains application-layer mTLS independent of VLAN
  or tunnel correctness, using the qualified CH v53 feature instead of a
  proxy or custom protocol.
- Dedicated migration trust domain and agent-local private keys limit blast
  radius and keep migration secrets out of the control plane.
- Fail-closed preflight and agent revalidation prevent mid-transfer failures
  from missing/expired/mismatched material.

### Negative

- Operators gain a fourth trust domain (migration CA) and must provision/store
  its issuer key on the CP and rotate/enroll migration identities.
- Every `tcp:` migration now requires valid material; unprovisioned clusters
  fail closed until the migration CA and agent identities are rolled out.
- Private-key material must be materialized per migration and cleaned up
  safely; CH v53 reads files from disk and offers no in-memory key injection or
  client-identity pinning.
- Additional operational failure modes (CA rotation ceremony, rotation during
  transfer, expiry horizon, cleanup) and qualification cost.

### Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Private key or PEM leaks via CP journal/log/error | Low | Critical | Agent-local keys + CSR issuance; no keys in CP responses/inventory/logs; secret-redaction tests; confined `0700`/`0600` dirs |
| Material deleted/rotated mid-transfer | Low | High | Immutable snapshot per migration; rotation never mutates snapshots; cleanup only after worker termination; validity horizon |
| Mismatched/missing material causes mid-transfer failure | Medium | High | Mandatory preflight on fresh both-side metadata + agent revalidation before `migration_intent`/side effects; fail-closed dispatch |
| Any valid migration client cert can reach receiver (CH no identity pinning) | Medium | Medium | Dedicated CA, per-node unique certs, revocation/preflight identity checks, mandatory D-CL7 network isolation; residual documented |
| Runtime failure misclassified as source-resumed or cutover | Medium | Critical | Verify CH v53 handshake-before-pause behavior; require observed source-running proof; no auto-resume on TLS string alone; tests |
| Seccomp/VMM user cannot read snapshot | High (confirmed on pinned v53.0) | High | Wave 6 confirmed v53.0 default seccomp kills `migration-worker` on `open`; v54.2 includes `SYS_open`/`SYS_stat` and passed limited adapter-level production-default runs, but full #448 D6-(b) requalification and the `SYS_restart_syscall` rule gap remain unresolved; no pin move/qualification yet (#1246 open) |
| Pinned CH v53.0 affected by reviewed upstream advisories | High (confirmed on pinned v53.0) | High | `GHSA-3r3x-6hgg-2m38` affects `<= v54.0` (patched `v53.1`/`v54.1`); `GHSA-v7p5-939x-236r` / `CVE-2026-149223` affects `<= v54.1` (patched `v55.0`/`v54.2`). v54.2 is the leading unqualified candidate; full #448 D6-(b) requalification is required before any pin move; no pin move/qualification yet (#1246 open) |
| Rollout breaks `tcp:` migration until all nodes upgraded/provisioned | Medium | Medium | Capability token + CP-first rollout; explicit precondition refusal; `unix:` unchanged; documented operator procedure |

## Alternatives considered

| Alternative | Why rejected |
|---|---|
| Reuse node client/server enrollment identity | Cross-protocol trust blast radius; server IP SAN is `agent_advertise_addr`, not migration address; migration address change would force dispatch-identity rotation. |
| Reuse stord migration mTLS identities/config | Different protocol/daemon/trust boundary; stord configs are independent; coupling VMM stream to stord certs mixes roles and rotation. |
| CP-generated migration keypairs returned in enrollment responses | Exposes migration private keys to the control plane, violating least privilege and L3b's no-private-key-to-CP constraint; CSR issuance keeps keys agent-local. |
| Operator-configured static `tls_dir` files in `/etc` | Shared mutable directory across migrations, rotation/cleanup race, path outside runtime confinement, operator copying keys manually; violates per-migration snapshot/lifecycle. |
| TLS terminator/proxy in front of CH | New data-path proxy and second protocol termination; CH v53 provides native `tls_dir`; proxy rejected. |
| Plaintext `tcp:` with network isolation only | Sensitive guest memory encryption would still depend on VLAN/tunnel correctness alone; rejected by #1246. |
| Keep TLS optional via toggle | Risks silent plaintext fallback and an unqualified insecure mode; TLS is mandatory for `tcp:`. |
| `unix:` TLS too | CH rejects combining `tls_dir` with `unix:`; same-node path is unchanged. |

## Related documents

- [`chv-live-migration-v1`](../contracts/chv-live-migration-v1.md)
- [`live-migration-cluster-spec`](../cluster/live-migration-cluster-spec.md)
- [ADR-033 — Live Migration on Shared Storage](033-live-migration-shared-storage.md)
- [`core-managed-live-migration-design.md`](../cluster/core-managed-live-migration-design.md) §7
- [`cloud-hypervisor-reference.md`](../ops/cloud-hypervisor-reference.md)
- [`chv-cluster-compatibility-matrix-v1.md`](../contracts/chv-cluster-compatibility-matrix-v1.md)
- [`multi-host-pki.md`](../../runbooks/multi-host-pki.md) (existing CA trust-domain precedent; migration CA is a separate trust domain)
- [E09 live migration epic](../../plans/epics/cluster-1.0/E09-live-migration.md)
- `vm-migration/src/tls.rs`, `vmm/src/api/mod.rs`,
  `vmm/src/migration/transport.rs` in the pinned Cloud Hypervisor v53.0
