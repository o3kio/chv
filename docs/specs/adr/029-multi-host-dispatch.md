# ADR-029 — Multi-Host Dispatch: Opt-In Agent gRPC over mTLS

## Status

Accepted — P1 transport implemented and lab-exercised, and per-node agent
credentials implemented and unit/integration-tested; **[CODE-SUPPORTED,
UNQUALIFIED]**, not qualified or supported (ratified 2026-11-03;
implementation status reconciled 2026-12-16 with #1054). The decisions (D-MH1–D-MH8) are ratified at Gate P0 of the
transition plan. A qualified or supported multi-host posture still requires
the P1 dispatch gate, and console routing requires the P2 gate. This ADR:

- implements the external transport already required by
  [ADR-002](002-control-plane-boundary.md) ("gRPC over mTLS") for the
  control-plane → agent hop;
- supersedes the declared single-host posture recorded in
  [`../../DEPLOYMENT-ARCHITECTURE.md`](../../DEPLOYMENT-ARCHITECTURE.md) §8
  decision D1 (option (b), 2026-10-30);
- does **not** supersede ADR-021 (tenant fabric) or ADR-028 (storage
  authority).

The qualified and supported deployment posture remains single-host. The
decision text below is the ratified design baseline; only statements explicitly
identified as implementation status describe shipped code.

**Single-host path (implemented, #662; per-node credential #1054):** the
control-plane → agent hop is gRPC over a `0600` Unix-domain socket, and
accepted connections are filtered by Unix `SO_PEERCRED` UID before HTTP/2
starts. Each RPC carries a per-node credential bound to one node id and
audience `chv:agent:<node_id>` (`x-chv-node-credential-*` metadata,
constant-time comparison in the agent interceptor; §6.2). The credential is
minted at enrollment, rotated atomically with the node certificates, and
revoked per node (§3, §6.2). The legacy shared bearer token
(`x-chv-agent-token`, #662) is retained only as a single-host compatibility
path for nodes/agents without a per-node credential; it is not per-node
isolation and is never sent on the multi-host path. Per-purpose secrets are
split under `[secrets]` so the legacy agent token, console key, user-session
key, and credential-encryption key are not the same value.

**Remote path (implemented, E01 #863; per-node credential #1054):** the
TCP/mTLS transport described below is code-supported and lab-exercised, but it
is not qualified or supported. An agent on another host is unreachable from
the default single-host configuration; reaching it requires an explicitly
configured multi-host topology, and multi-host enrollment/dispatch requires the
per-node agent credential and fails closed without it. The nested-KVM evidence
is indexed by
[E01](../../evidence/cluster-1.0/E01-transport.md), including the
[package-installed three-node lane](../../evidence/cluster-1.0/2026-12-15-e01-three-node-transport.md).
It does not satisfy the separate-host qualification gate below and makes no
`MULTI-HOST-VERIFIED` claim.

## Date

2026-11-02

## Ratification

- **Date:** 2026-11-03
- **Ratified by:** project maintainers
- **Scope:** the 15 Gate P0 decisions — D-MH1–D-MH8 (this ADR) and
  D-VS1–D-VS7 (the volume-backend contract) — plus P0.6 of the transition
  plan (`project_id` = VM tenant id; `seed_from` refused for Volvisor-owned
  volumes).
- **Status at ratification:** accepted as the design baseline.
  **Implementation was pending** — no multi-host dispatch or Volvisor code
  existed at that time. Capability claims remained gated by the P1/P2
  (multi-host) and P3/P4 (Volvisor) evidence gates.

**Current implementation status (2026-12-16):** E01 (#863) has since
implemented the ADR-029 P1 TCP/mTLS transport and exercised it on nested-KVM
labs. #1054 implemented per-node control-plane → agent credentials with
node/audience binding, encrypted storage, atomic rotation with node
certificates, isolated revocation, and audit binding evidence (unit and
integration tests; §6.2). Neither the E01 labs nor the #1054 tests pass the
separate-host qualification gate or change the supported envelope
(`[CODE-SUPPORTED, UNQUALIFIED]`). Volvisor integration remains design-only
and unintegrated under ADR-028. The P1/P2 and P3/P4 evidence gates continue to
govern capability claims.

The decision statuses are recorded in
[`../../plans/2026-11-02-multihost-and-volvisor-transition.md`](../../plans/2026-11-02-multihost-and-volvisor-transition.md)
§4 and §7 (Gate P0).

## Context

### 1. The ratification-time transport gap

ADR-002 originally stated that the control plane communicates with
`chv-agent` over "gRPC over mTLS" with certificate-based steady-state trust.
At ratification, ADR-002 had been corrected: the shipped single-host hop was
gRPC over a local Unix-domain socket with a per-request bearer token and Unix
peer-UID checks (#662), while multi-host mTLS was design-only. The following
pre-E01 code references and consequence are preserved as the historical
problem statement, not as current transport status:

- the control plane resolved `agent_socket_pattern` to a **filesystem path**
  and connected with `UnixStream::connect`
  (`crates/chv-controlplane-service/src/node_client.rs:204-211`);
- the agent served gRPC only from a `UnixListener`
  (`crates/chv-agent-core/src/agent_server.rs:181-188`);
- the address was *derived* from the node id, never learned
  (`crates/chv-controlplane-service/src/migration.rs:1654`);
- the resolution was used by dispatch surfaces across `orchestrator.rs`,
  `migration.rs`, `migration_reaper.rs`, `overlay.rs`, and `lifecycle.rs`.

Consequence at that time: a control plane could not reach an agent on another
host, by construction. E01 later added the explicit TCP/mTLS path; the
qualified and supported envelope remains single-host.

### 2. The surrounding pieces already assume a fleet

The enrollment protocol is transport-neutral (bootstrap token, certificate
issuance, `CN = <node_id>`, serial recording). `NodeInventory` already
carries `vtep_ip`, `wireguard_public_key`, `underlay_mtu`, and
`authority_mode`. `nodes.agent_ws_address` exists and the BFF already returns
a node-addressed `/ws/vms/{node_id}/…` console URL (the nginx example proxies
it). `peer_identity.rs` already extracts a node identity
from a peer certificate and rejects an asserted `node_id` that does not match
it. At that point, the missing piece was the transport, not the model.

### 3. Two exposures at ratification

- The then-current control-plane gRPC listener was contractually loopback-only
  (`DEPLOYMENT-ARCHITECTURE.md` §3.1) and its install-time certificate had
  SANs `localhost`/`127.0.0.1` only (`scripts/install.sh`). A remote agent
  could not enroll against that default even if a listener were opened.
- **Historically**, every CHV service shared one symmetric `jwt_secret`
  (`crates/chv-config/src/lib.rs`; `scripts/install.sh` wrote the same value
  into the control-plane and agent configs). #662 replaced that with separate
  `[secrets]` keys for user sessions, console tokens, the agent token, and
  credential encryption, derived from the legacy master only when omitted. A
  fleet originally still shared the console key across the control plane and
  its agents, so any node holding it could mint a console token accepted by
  another node. #1348 closes that trust-root gap for the managed relay with a
  control-plane-only Ed25519 signing keypair and node-bound signed ticket
  claims: the control plane signs `{sub, username, aud, exp, jti, node_id}`,
  and agents hold only the public verification key. There are no per-node
  signing keys; a compromised node holds no ticket-minting capability. The
  per-node agent dispatch credential implemented in §6.2 addresses dispatch
  authentication, not ticket minting. Legacy HS256 remains single-
  host/loopback compatibility only when no hardened keys are configured and
  is rejected by hardened agents and for the managed remote relay.

### 4. Why now

Volvisor integration (ADR-028) is per-node and therefore compatible with a
single host, but the rest of the product direction — fleet networks
(ADR-021), per-node storage placement, node drain — assumes more than one
node. Continuing to expose only a local socket forces every future feature to
be designed twice.

### 5. Constraints

- Single-host installs MUST keep working with no new listener, no new
  certificate, and no new failure mode.
- The control plane remains a single active authority (ADR-011, amended by
  ADR-051: one passive, non-serving SQLite replica is permitted). This ADR
  does not introduce control-plane HA or automatic failover. The
  authenticated agent channel defined here is reused by ADR-051 for the
  additive passive receiver/acknowledgement RPC.
- Cloud Hypervisor remains reachable only through `chv-agent` (ADR-002).
- Tenant L2 across hosts remains ADR-021's problem; this ADR only makes
  remote dispatch possible.
- No component may be publicly exposed. The nginx edge remains the only
  externally listening surface.

## Decision

### 1. Transport

`chv-agent` MAY serve its gRPC surface over TCP with **mandatory mutual TLS**.
The Unix socket remains the default and remains supported indefinitely for
same-host deployments.

Both listeners may run concurrently. Enabling TCP MUST NOT disable or alter
the Unix path.

Plaintext gRPC, `client_auth_optional`, and TLS without a client CA are
prohibited. A server that cannot build its TLS configuration MUST refuse to
start; there is no "continue insecurely" mode (`CHV_ALLOW_INSECURE` remains a
dev-only compile-time feature and MUST be refused when
`deployment.topology = multi-host`).

### 2. Listener exposure

| Listener | Default | Multi-host | Rule |
|---|---|---|---|
| Control-plane gRPC | `127.0.0.1:8443` | operator-declared management `bind` | mTLS, node CA as client CA |
| Control-plane HTTP/BFF | `127.0.0.1:8080` | unchanged | never exposed directly |
| Agent gRPC | absent | operator-declared `bind` + `advertise_addr` | mTLS, control-plane client CA only |
| Agent console | `127.0.0.1:8444` | unchanged loopback `127.0.0.1:8444`; no automatic exposure | legacy opt-in only; remote path is BFF → agent mTLS gRPC (§6.1) |
| Agent metrics | loopback | unchanged | outbound reporting is the primary path |

Rules:

1. TCP listeners are enabled only by explicit configuration. Absence of a
   block is not an error.
2. `0.0.0.0`/`::` binds are refused unless `allow_wildcard_bind = true`
   **and** `advertise_addr` is set.
3. A bind failure is fatal. No random-port fallback.
4. Actual bound address, protocol, and TLS posture are logged at startup and
   reported in inventory.
5. `deployment.topology = multi-host` is a declaration, not a switch: it
   MUST fail startup if a required listener/certificate/address is missing.

Default agent gRPC port: **9443/tcp**. It is a new entry in the §3.1 contract
and MUST NOT collide with the console (`8444`), CP gRPC (`8443`), stord
migration receiver, or fabric ports.

### 3. Identity model

Node identity splits into two purposes with two key pairs:

| Identity | Issued by | EKU | Used for |
|---|---|---|---|
| `node-client` | control-plane node CA | `clientAuth` | agent → CP enrollment, reports, acks |
| `node-server` | control-plane node CA | `serverAuth` | CP → agent dispatch |

Both carry the same `node_id`. A stolen client key cannot impersonate a node's
server, and vice versa.

The existing `/etc/chv/certs/agent-client.{crt,key}` (`CN=<node_id>` with
`DNS:<node_id>` SAN, issued by the installer) is the enrollment bootstrap
credential, not the steady-state `node-client` identity. The two MUST NOT be
conflated; the bootstrap certificate is retired once enrollment completes.

**Certificate classes (implemented, #1350).** To enforce that separation,
issued node leaves carry an explicit OU marker: `chv-cert-class=managed` for
steady-state/rotation identities and `chv-cert-class=bootstrap` for short-lived
enrollment identities (clientAuth only, no serverAuth). `EnrollNode` accepts
bootstrap-class leaves (and unmarked legacy leaves only under the explicit
compatibility gate); steady-state, rotation, and reporting RPCs accept only
managed-class leaves (plus unmarked legacy while the gate is open). Setting
`CHV_STRICT_NODE_CERT_CLASS=1` closes the legacy window and rejects unmarked
leaves everywhere. The class is derived from the presented X.509 leaf, never
from wire fields or tokens. Invitation and cancellation paths synchronously
retire bootstrap serials on consume/cancel/expiry.

**Token-only CSR enrollment (implemented, #1350).** `EnrollmentService` also
exposes unauthenticated-at-TLS-level `GetEnrollmentTrust` (public CA PEMs only)
and bearer-token `JoinNode`: the agent generates keypairs locally, submits
CSRs, and receives managed-class client/server leaves plus the one-time
per-node credential, with node private keys never leaving the host. The gRPC
listener admits missing client certificates only for these methods; all
enrollment admin/read BFF routes remain authenticated, CSRF-protected, and
role-gated over the existing WebUI edge.

The control plane has its own client identity for dispatch:

| Identity | Issued by | EKU | Used for |
|---|---|---|---|
| `chv-controlplane-client` | **dedicated control-plane client CA** (sub-CA or separate root) | `clientAuth` | CP → agent dispatch |

The agent MUST trust only the control-plane client CA for its TCP listener.
Node certificates are signed by the node CA and therefore structurally cannot
authenticate to a peer agent. A CN allowlist against the shared node CA is
explicitly rejected as the boundary: one configuration mistake turns every
node into a control plane.

Certificate content rules:

1. The first DNS SAN of a node certificate MUST be exactly `node_id` (the
   value used as the TLS server name and by
   `peer_identity::parse_node_id_from_der`, which takes the first DNS SAN).
   Additional SANs MUST be appended after it or expressed as IP SANs.
2. Server certificates MUST include the node's `advertise_addr` as an IP SAN
   (and the management DNS name if one is used). A missing advertised
   identity is a startup error.
3. The control-plane server certificate MUST include the address agents dial
   (`control_plane_addr` host) as a DNS or IP SAN. The current
   `localhost`/`127.0.0.1`-only certificate is insufficient for multi-host.
4. EKUs are explicit. `keyUsage` is `digitalSignature` (+ `keyEncipherment`
   for RSA).
5. Serial numbers are recorded in `nodes.certificate_serial` and checked against
   the `node_certificate_revocations` denylist by the gRPC peer-identity
   interceptor on every steady-state production mTLS request (#661); the
   token-authenticated `EnrollNode` recovery path is excepted. The table is the source
   of truth; a startup-loaded, atomically refreshed in-memory snapshot keeps the
   synchronous interceptor off the database hot path. Production startup fails
   closed if the snapshot cannot be loaded. There is no CRL/OCSP infrastructure
   in v1; **bounded certificate lifetimes** (not-before = now − 5 min,
   not-after = now + 90 days) plus the denylist are the revocation story.
   Revoking a serial also burns rotation for it — the store's compare-and-swap
   refuses to exchange a revoked serial for a new certificate — so the node must
   re-enroll. The enrollment service uses an identity-only interceptor so a
   revoked node can present a one-time bootstrap token to `EnrollNode` (the
   token is the authentication factor); `RotateNodeCertificate` re-checks the
   denylist and every steady-state service keeps full enforcement.
   Residual risk: serials are 32-bit `gen_short_id()` values and
   `nodes.certificate_serial` is not UNIQUE, so a fresh serial can collide with
   another node's active serial; minting retries only on collisions with
   *revoked* serials. A uniqueness constraint or wider serials is a follow-up.
   Operators revoke through the admin-only `POST /v1/nodes/revoke-certificate`
   route (`chvctl node revoke-certificate`); see
   [`docs/runbooks/node-certificate-compromise.md`](../../runbooks/node-certificate-compromise.md).
   Node identity revocation also retires that node's active per-node agent
   credential rows in the same containment transaction (§6.2); other nodes are
   unaffected.

The CP MUST verify that the agent's server certificate chains to the node CA,
carries `serverAuth`, and has `CN == expected node_id` for the endpoint being
dialled. Certificate validity alone is not authorization: without the CN
check, any node can answer for any other node.

The control-plane side of the hop has its own server identity:

| Identity | Issued by | EKU | Used for |
|---|---|---|---|
| `chv-controlplane-server` | operator-provisioned control-plane server CA | `serverAuth` | node → CP enrollment and reporting |

The agent MUST verify that the CP server certificate chains to the
control-plane server CA and carries the `control_plane_addr` host as a DNS or
IP SAN. This trust anchor MUST be available to the node *before* enrollment:
the TLS connection that carries enrollment is what needs it. It is therefore
delivered out-of-band (operator-installed CA file, or a fingerprint-verified
bootstrap bundle), never learned from the enrollment response. The CP server
CA MUST NOT be the node CA.

The agent MUST additionally verify that the presented client certificate has
`CN == "chv-controlplane-client"` (or the configured
`allowed_client_identity`) in addition to chaining to the CP client CA. The
subject CN is authoritative: a DNS SAN that merely carries the same name is not
accepted. The control plane refuses such a certificate at startup, and the agent
refuses it when it arrives, so a SAN-only dispatch identity fails closed on both
sides rather than passing startup and failing every dispatch.

### 4. Endpoint authority

A node's endpoint is learned, not derived:

```text
agent_grpc_address = advertise_addr ":" agent_grpc_port
agent_grpc_server_name = node_id
```

- `advertise_addr` is an explicit operator value or is derived from a named
  interface. It MUST be a unicast address that is neither loopback,
  unspecified, link-local, nor multicast.
- Auto-detection with multiple candidates is refused, not resolved by
  "first non-loopback".
- The agent reports `advertise_addr`, `agent_grpc_port`, and its transport in
  enrollment and in every inventory cycle (additive proto fields).
- The CP persists the values and `agent_endpoint_generation`.
  Re-enrollment, address change, or certificate rotation increments the
  generation and evicts the pooled client.
- The CP MUST NOT derive an endpoint from `node_id`, a hostname convention,
  or the pattern that produced Unix socket paths.

### 5. Dispatch

A single resolver owns endpoint selection:

```text
NodeEndpoint = Unix { path } | Tcp { host, port, server_name }
```

- Every dispatch call site uses the resolver. No call site constructs a
  socket path.
- The client pool is keyed by `(node_id, endpoint_generation)`.
- Failure semantics are unchanged: the same circuit breaker, the same
  per-method keys, the same timeout-to-`BackendUnavailable` mapping.
- A TCP dial failure MUST NOT fall back to a Unix path. Fallback would hide a
  misconfigured node behind a successful local operation.

### 6. Console and per-node dispatch credentials

#### 6.1 Console

**Status: [CODE-SUPPORTED, UNQUALIFIED] (#1348).** The browser-facing console
still terminates at the control-plane/BFF HTTP surface behind the nginx edge;
it is not served by the agent gRPC listener. The **node** side of a serial
console session and bounded boot-log reads are carried as RPCs on the existing
agent mTLS gRPC listener (`AttachConsole`, `ReadBootLog`), so no new node port
is opened and the browser never talks to `chv-agent` directly (ADR-044).

- The managed remote path is: browser WebSocket → edge/BFF same-origin
  `/ws/vms/{node_id}/{vm_id}/console` → existing `NodeClientPool` mTLS/UDS
  dispatch → agent `ConsoleService`. `POST /v1/vms/console` boot-log reads use
  the same agent `ReadBootLog` RPC instead of a CP-local file.
- `console_bind` remains `127.0.0.1:8444` for all-in-one and node roles. It is
  never exposed automatically or required for remote console access. Direct
  non-loopback/TLS console bindings, `agent_ws_address` browser connections,
  `?proxied=false`, and nginx `$ws_backend`/`chv-console-backends.conf`
  mappings are **legacy/direct mode** preserved only for explicit operator
  opt-in (`console_legacy_direct_enabled = true`, default `false`). The
  managed installer/nginx route sends `/ws/vms/...` to the BFF at
  `127.0.0.1:8080` and never falls back to dialling `:8444`.
- Console and boot-log RPCs are defense-in-depth authenticated in addition to
  the control-plane mTLS/per-node credential channel: the agent validates the
  short-lived ticket signature, expiry (5 s leeway), audience
  (`chv:console` vs `chv:console-log` domain separation), subject (`vm_id`),
  required `jti`, and exact node binding (`node_id` claim equals the local
  agent's configured node id).
- Ticket key model: the control plane holds a single CP-only Ed25519 signing
  keypair (PKCS#8 PEM at `[secrets] console_ticket_signing_key_path`); each
  agent holds only the matching SPKI public verification key (PEM at
  `[secrets] console_ticket_verify_key_path`) and no signing material. The
  signed claims bind `node_id`, `aud`, `sub` (VM), and a unique `jti`, so a
  ticket minted for one node/VM/audience is refused everywhere else. There
  are **no per-node signing keys**; a compromised node cannot mint tickets
  accepted by itself or another node, and a stolen ticket is single-use and
  expires within the 60 s TTL. The shared legacy `jwt_secret`/`console_jwt`
  is not the cross-host trust root; a configured agent verification key
  accepts only EdDSA tickets and rejects HS256. The consumed ticket set is
  keyed by `jti`, retained until expiry, and fails closed rather than
  evicting unexpired tickets under pressure.
- Rotation and rollback implications: verification supports a single active
  public key, with no online overlap/dual-key window. Rotating requires
  generating a new CP signing keypair, installing the new private key on the
  control plane and the matching public key on every agent, and restarting
  both sides; until all sides match, new tickets fail closed with typed
  authentication/`CONSOLE_ROUTE_UNAVAILABLE` refusals (plan a brief cutover
  window). Rollback restores the previous private/public pair on both sides
  and restarts them. If the CP private key is compromised, replace the
  keypair on the control plane and every agent; agents never held signing
  capability, so no node signing key needs revocation.
- The agent applies per-VM connection rate limiting, bounded concurrency,
  64 KiB frames, resize validation `1..=1000`, 300 s idle timeout, bounded
  scrollback, lossy live lag, and VM stop/delete/shutdown drain semantics.
  Initial attach accepts `0/0` to keep the current size; every mid-session
  resize frame with zero or `>1000` dimensions is refused with typed
  `CONSOLE_INVALID_ARGUMENT` instead of saturating or being ignored.
  Boot-log reads accept only `vm_id` plus bounded tail options, use shared id
  validation, reject path escape/symlink surprises, and cap output at 256 KiB
  / 500 lines with truncation metadata.
- Inventory capability advertisement gates the BFF bridge: a node that does
  not advertise console RPC support produces a typed
  `CONSOLE_ROUTE_UNAVAILABLE` refusal, never a silent fallback to `:8444`.
- The nginx edge remains the only browser-facing surface; `:9443` (or the
  single-host Unix socket) remains the existing management transport only and
  must be restricted to the control-plane/management network.
- The BFF emits explicit allowlisted audit rows for `console.issue`,
  `console.attach`, `console.close`, and `console.boot_log_read` (actor, VM,
  node, bounded result/mode, non-credential ticket `jti`) and content-free
  operation/session/frame/byte metrics. Tickets, console frames, boot-log
  content, and raw error text are never recorded in audit metadata or metric
  labels.
- Live qualification evidence (single-host UDS bridge and multi-host mTLS
  bridge: cross-node ticket rejection and replay, revocation, credential
  rotation, old-agent refusal, VM stop/delete drain, reconnect/backpressure,
  and no-`:8444` firewall evidence) has not been captured yet; the claim tier
  remains `[CODE-SUPPORTED, UNQUALIFIED]` and must not be presented as
  `MULTI-HOST-VERIFIED` until that evidence exists.
- Nodes enrolled through the online add-host/join-token paths start with
  `console_enabled = false` and do not write or materialize
  `/etc/chv/jwt.secret`; hardened console access requires the configured
  CP/agent console key material, never the shared symmetric secret. Skipping
  the console secret materialization is deliberate and is not a silent
  fallback to the shared symmetric secret. With `console_enabled = false` the
  legacy loopback listener stays off; a configured
  `console_ticket_verify_key_path` enables only the hardened EdDSA RPC path
  and its `console.rpc-v1` advertisement. Without that verification key, a
  disabled or multi-host agent installs no console service, advertises no
  console capability, returns typed `CONSOLE_UNAVAILABLE`, and refuses the
  legacy HS256 fallback.

#### 6.2 Per-node agent dispatch credential (implemented, #1054)

**Status: [CODE-SUPPORTED, UNQUALIFIED].** The control-plane → agent dispatch
credential is no longer fleet-wide on new paths. Multi-host remains
code-supported and unqualified; this implementation does not pass the
separate-host qualification gate or change the supported envelope.

- The control plane mints an opaque 256-bit credential at enrollment and on
  every successful `RotateNodeCertificate`, atomically with the node row and
  certificate serials. It has a credential id (`chv-cred-…`), a per-node
  monotonic epoch, and audience `chv:agent:<node_id>`. The response returns
  the secret exactly once; the store keeps only its encrypted ciphertext
  (`node_agent_credentials`, mode-protected by the credential-encryption key)
  and metadata. The secret is never stored in `cache.json`, logs, argv, or
  audit rows.
- The agent persists the credential as `node-credential.json` (mode `0600`,
  schema 1) inside the enrolled identity generation alongside the certificates,
  validates regular-file mode/owner/path confinement (rejecting symlinks and
  path escape) plus node id and audience on every load, and installs it in the
  live authentication state. A credential issued to node A is rejected by
  node B; rotation replaces it immediately so the previous credential stops
  authenticating. Once adopted, a credential is never downgraded back to the
  legacy-compatible state; a missing/invalid recorded credential or failed
  post-rotation auth refresh fails closed.
- Dispatch resolves the active credential for the target node before using a
  pooled channel and re-resolves on reuse. Rotation changes the credential id
  and evicts only the affected node's pooled channel; whole-node revocation of
  node A retires its active credential and evicts its channel without affecting
  node B. Explicit-serial revocation retires the active credential atomically
  only when the serial is the node's current client or server serial; a
  stale/previous/nonexistent serial is denylist-only and leaves the healthy
  active credential intact. Missing, stale, revoked, wrong-audience, malformed,
  or undecryptable credentials fail closed. Multi-host dispatch never sends the legacy shared
  token and requires a per-node credential; multi-host enrollment refuses to
  issue identities without the credential repository, and a multi-host agent
  refuses to start without its persisted credential (unless the dev-only
  insecure bypass is explicitly enabled).
- Legacy compatibility is bounded to single-host deployments when a node/agent
  has no per-node credential (pre-#1054 upgrade path). A node with credential
  history whose active credential was revoked never falls back to the shared
  token, and an agent that has a per-node credential configured never accepts
  the legacy header as a downgrade.
- Audit evidence for authenticated gRPC rows records the non-secret binding
  fields (`peer_node_id`, `certificate_serial`,
  `node_credential_id`, `node_credential_node`,
  `node_credential_audience`, `node_credential_epoch`) and never the secret.
  The `node_credential_*` fields are derived server-side from the active,
  non-revoked credential row keyed by the transport-verified `PeerNodeId` for
  certificate-authenticated mTLS handlers; client-supplied
  `x-chv-node-credential-*` headers are ignored for audit and cannot fabricate
  evidence, and anonymous bootstrap-token enrollment rows emit none. BFF
  certificate revocation records the credential ids retired by that request in
  its audit event and response.
- Verification is unit/integration evidence in this repository (store
  encryption/migration/rotation/revocation isolation, pool resolution and
  eviction, agent node/audience rejection over UDS, enrollment persistence
  mode/binding, audit allowlist/evidence, and BFF revocation paths). It is not
  separate-host qualification evidence and is not an E13 `MULTI-HOST-VERIFIED`
  claim.

### 7. Deployment declaration

`deployment.topology` is required in multi-host installs:

| Value | Required listeners | Refused |
|---|---|---|
| `single-host` | CP gRPC loopback | remote agent TCP (the agent refuses `[agent.grpc]` without a `multi-host` declaration; the CP also refuses to dial TCP endpoints) |
| `multi-host` | CP gRPC on management bind; per-node agent TCP | loopback-only CP gRPC; wildcard bind without advertise; `CHV_ALLOW_INSECURE`; legacy EKU mode (certificates with no explicit extended key usage) |

Startup validation compares the declaration against the actual configuration
and exits non-zero on mismatch. The declaration is also written into
inventory so the control plane can refuse to place workloads on a node that
claims a topology it does not implement. The agent enforces its half locally:
it refuses `[agent.grpc]` unless its own config declares
`deployment.topology = multi-host`.

## Invariants

1. **I1** — No plaintext gRPC and no optional client authentication on any
   listener.
2. **I2** — An agent accepts control-plane clients only from the dedicated
   CP client CA; node certificates are rejected for that role.
3. **I3** — The control plane accepts an agent server certificate only when
   its CN equals the expected `node_id`.
4. **I4** — A node's endpoint comes from persisted advertised state and is
   never derived from `node_id`.
5. **I5** — A dispatch failure never falls back to a local Unix socket.
6. **I6** — Single-host configuration is behaviour-identical to the current
   release: same listeners, same certificates, same defaults, no new
   listener opened.
7. **I7** — Certificate or address rotation invalidates pooled clients before
   the next dispatch.
8. **I8** — `deployment.topology = multi-host` refuses to start when any
   required listener, certificate, or advertised address is missing.
9. **I9** — Console tokens are audience-scoped (`chv:console` vs
   `chv:console-log`), bound by signed claims to `node_id`/`vm_id`, carry a
   required `jti`, and are signed by a CP-only Ed25519 keypair whose public
   verification key is the only key material on agents; there are no per-node
   signing keys and no cross-host symmetric secret is accepted for the managed
   relay. Remote console/boot-log traffic rides the existing agent mTLS gRPC
   listener/UDS through the BFF, never a new node port or a `:8444` fallback;
   legacy direct mode is explicit default-off operator opt-in.
10. **I10** — Every negative identity case has a test that fails closed
    (peer agent, wrong CN, expired cert, revoked serial, wrong CA).
11. **I11** — The §3.1 listener table in `DEPLOYMENT-ARCHITECTURE.md` is
    updated in the same change that adds a listener.
12. **I12** — ADR-002's rule that only `chv-agent` reaches Cloud Hypervisor
    is unchanged; the new listener adds no VMM surface.
13. **I13** — Per-node agent credentials are bound to one `node_id` and
    audience `chv:agent:<node_id>`; the secret is never shared across nodes,
    logged, cached in `cache.json`, or written to audit rows. Multi-host
    dispatches fail closed without a valid credential.
14. **I14** — Rotating or revoking one node's certificate/credential lineage
    retires that node's active credential and pooled channel without affecting
    another node.

## Consequences

### Pros

- Implements the transport ADR-002 already requires.
- Unblocks fleet placement, node drain, remote console, and per-node storage
  without redesigning the operation model.
- Keeps the single-host path untouched and reversible.
- Separates node and control-plane identities before there is a fleet to
  retrofit.

### Cons

- Adds an exposed listener and a new certificate lifecycle.
- Requires an operator-managed management network (or an explicit decision to
  share one).
- Adds endpoint state to the node model and a generation to invalidate it.
- Mixed-version fleets need a compatibility window during rollout.

### Risks and mitigations

| Risk | Mitigation |
|---|---|
| A node certificate is accepted as a control-plane client | Dedicated CP client CA; explicit negative test in the gate |
| One call site keeps using Unix paths, silently limiting the fleet | Single resolver; CI check forbidding `UnixStream::connect` outside the transport module |
| Certificate SAN changes break `peer_identity` | Keep `node_id` as DNS SAN index 0; test the parser against new certificates |
| Operators expose the agent listener to the internet | Wildcard guard, documented exposure rule, startup refusal without `advertise_addr` |
| Console secret reuse across the fleet | Asymmetric, audience-scoped tokens; no shared `jwt_secret` path for console |
| One node's dispatch credential replayed against another node | Credential id/secret bound to node id + `chv:agent:<node_id>` audience and checked in constant time; node A credential rejected by node B test |
| Revoked/rotated node keeps dispatching with an old pooled channel | Pool re-resolves the active credential id on every reuse and evicts only the affected node; fail-closed tests |

## Rejected alternatives

- **SSH tunnelling.** No application identity, no per-node authorization, no
  backpressure model, and a second credential system.
- **A sidecar per node.** Reintroduces the same transport problem with an
  extra process and no reduction in attack surface.
- **gRPC only over WireGuard.** Couples dispatch to the optional fabric
  (ADR-021); a node without the fabric would be unmanageable.
- **CN allowlist on the shared node CA.** One mistake turns every node into a
  control plane.
- **Deriving endpoints from `node_id`.** Works only for a hostname convention
  the operator cannot rotate.

## Qualification gates

Decision acceptance happens at Gate P0. Capability claims are gated by the
evidence in
[`../../plans/2026-11-02-multihost-and-volvisor-transition.md`](../../plans/2026-11-02-multihost-and-volvisor-transition.md):
the P1 dispatch gate below, plus the P2 gate for console routing and node
lifecycle.

1. Two separate hosts: enrollment, inventory, and dispatch (console is proven
   at the P2 gate).
2. Node A certificate rejected by node B's agent listener.
3. `CN=node-a` server certificate rejected when dialling `node-b`.
4. Plaintext, optional client auth, wildcard-without-advertise, and
   loopback-only CP gRPC under `multi-host` all refuse startup.
5. Endpoint generation change evicts the pooled client.
6. Single-host regression suite is unchanged.
7. Revoked serial cannot reconnect.
8. Per-node agent credential issued to node A is rejected by node B, and
   rotation/revocation of node A does not affect node B.

No `MULTI-HOST-VERIFIED` claim may be made from container legs or from
multiple processes on one kernel. The gate requires separate kernels or
separate machines.

## Related

- [ADR-002 — Control Plane to Node Boundary](002-control-plane-boundary.md)
- [ADR-011 — Single-Node Control Plane](011-single-node-controlplane.md)
- [ADR-021 — Stretched-L2 Fabric](021-stretched-l2-vxlan-her-wireguard-fabric.md)
- [ADR-028 — Volvisor Storage Orchestration](028-volvisor-storage-orchestration.md)
- [`../../DEPLOYMENT-ARCHITECTURE.md`](../../DEPLOYMENT-ARCHITECTURE.md) §3, §5 UC-6, §8 D1/D2
- [`../../plans/2026-11-02-multihost-and-volvisor-transition.md`](../../plans/2026-11-02-multihost-and-volvisor-transition.md)
- `crates/chv-controlplane-service/src/peer_identity.rs`
- `crates/chv-controlplane-service/src/node_client.rs`
- `crates/chv-agent-core/src/agent_server.rs`
- `crates/chv-controlplane-service/src/enrollment.rs`
