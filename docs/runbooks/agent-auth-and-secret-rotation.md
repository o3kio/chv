# Agent Authentication and Per-Purpose Secret Rotation (#662, #1054)

This runbook covers control-plane → agent authentication and the split of the
former shared `jwt_secret` into independent keys.

## Trust model

The control-plane → agent hop has two transports and one primary application
layer credential:

1. **Per-node agent credential (primary, #1054).** At enrollment and on every
   successful node certificate rotation, the control plane mints an opaque
   256-bit credential (`chv-cred-…`, 64 lowercase hex secret) bound to one node
   id and audience `chv:agent:<node_id>` with a monotonic per-node epoch. The
   secret is returned once in the enrollment/rotation response; the control
   plane stores encrypted ciphertext in `node_agent_credentials` using the
   credential-encryption key, and the agent persists it as
   `node-credential.json` (mode `0600`, schema 1) inside the enrolled identity
   generation. `cache.json` records only the path, never the secret.
2. **Transport checks.** On the single-host Unix socket (`0600`), the agent
   reads the connecting UID with `SO_PEERCRED` and drops the connection before
   HTTP/2 starts when the UID is not allowed (`[security]
   agent_auth_allowed_peer_uids`, empty = the agent's own effective UID,
   normally the same service user as the control plane). Remote (multi-host)
   dispatch is mTLS over TCP (ADR-029, E01): the agent's TCP listener verifies
   the control plane's client certificate against the dedicated control-plane
   client CA and accepts only `[agent.grpc].allowed_client_identity`; the
   control plane verifies the node's server certificate against the node CA
   with `server_name = node_id`. Deployment steps and the multi-host trust
   domains (node, CP server/client, and ADR-056 migration CAs) are in
   [`multi-host-pki.md`](multi-host-pki.md).

Every control-plane → agent RPC carries
`x-chv-node-credential-id`, `-secret`, `-node`, `-audience`, and `-epoch`
metadata. Duplicate or conflicting credential metadata headers are rejected.
The agent compares id, secret, node, audience, and epoch in constant time
before any handler runs and rejects missing, stale, rotated, revoked,
wrong-node, wrong-audience, malformed, or unconfigured credentials with
`UNAUTHENTICATED` (fail-closed). A credential issued to node A is rejected by
node B. Credential rotation changes the active credential id; the previous
credential stops authenticating and the control plane evicts only the affected
node's pooled channel. A node with a configured per-node credential never
accepts the legacy shared header as a downgrade.

The agent reads `node-credential.json` with a same-file-descriptor,
no-follow check: it must be a regular file, mode `0600`, owned by the agent's
effective UID, at exactly `{runtime_dir}/identity/<generation>/node-credential.json`
with no symlinked path components. A recorded credential whose file is missing
or invalid fails startup, enrollment finalization, and rotation closed; it is
never treated as legacy compatibility. Once a per-node credential has been
adopted, clearing it cannot re-enable the legacy token (the agent fails closed);
if refreshing the live auth state after a rotation fails, the agent retires
both credentials and shuts down for supervisor restart rather than keeping the
superseded credential accepted.

**Legacy shared token (compatibility only).** `x-chv-agent-token` / the
configured `agent_auth_token` remains only as a single-host compatibility path
for nodes/agents without a per-node credential (for example a pre-#1054
upgrade where enrollment has not yet issued one, or an older agent that ignores
the new headers). The control plane sends the legacy token alongside the
per-node credential on the single-host path only; multi-host never sends it.
An agent that has a per-node credential configured requires the per-node
credential. A node with credential history whose active credential was revoked
never falls back to the shared token. The shared token is fleet-wide and
provides no per-node containment.

On the agent, `allow_insecure_agent_auth = true` disables the application-layer
checks (and the Unix peer-UID gate). It is accepted only when
`[security] production = false`, requires a `dev`-feature agent build
(`cargo build --features dev`), logs loudly, and is for local development
only. A non-dev agent build refuses to start with it enabled. Multi-host
refuses the bypass for its credential requirement in production.

## Configuration keys

Both `controlplane.toml` and `agent.toml` accept:

```toml
[secrets]
user_jwt = "..."                 # control plane only
console_jwt = "..."              # must match on both sides
agent_auth_token = "..."         # legacy shared compatibility token; keep
                                 # matching on both sides during upgrades
credential_encryption = "..."    # control plane only; encrypts per-node agent
                                 # credentials and stored S3/NetBox secrets
                                 # (the agent ignores it)

[security]
production = true                # default
allow_insecure_agent_auth = false # control plane: validation only; agent: bypass
agent_auth_allowed_peer_uids = [] # agent only; empty = own euid
```

Every explicit secret value must be at least 32 characters, must not be the
shipped development placeholder, and must differ from every other purpose.
When a key is absent it is derived from the legacy `jwt_secret` with
HMAC-SHA256 domain separation. That keeps an existing single-host install
working, but the derived keys all rotate with the master. Use explicit values
to rotate each purpose independently. `agent_auth_token` does not configure
per-node credentials; those are issued automatically and never written to a
config file.

The control plane resolves the credential-encryption key using the same
precedence as stored backup credentials: `[secrets] credential_encryption` >
`[secrets] credential_encryption_file` > `CHV_ENCRYPTION_KEY_FILE` >
`CHV_ENCRYPTION_KEY` (deprecated); `CHV_JWT_SECRET` is never a fallback. The
packaged installs mint `/etc/chv/encryption.key` (mode `0600`) once. If the key
is missing or unusable, enrollment/rotation fails closed before consuming a
bootstrap token or minting certificates.

Generate keys with:

```bash
openssl rand -hex 32
```

Do not generate a fresh value on every restart: the control plane and agent
load their keys at startup, and console/user tokens minted under a previous
key stop validating.

## Migrating from the legacy shared `jwt_secret`

No configuration change is required for a single-host install: both processes
derive the same console and agent keys from a matching `jwt_secret`. The first
upgrade to the split keys still changes the effective user and console signing
keys, so **existing user sessions and any in-flight console URLs are
invalidated once** (users log in again and re-open the console; no VM is
interrupted and desired-state dispatch continues). If preserving existing user
sessions matters, set `[secrets] user_jwt` to the old `jwt_secret` before the
upgrade; console must still use a different value because the two purposes may
not share a key.

To move to independent secrets, do it purpose by purpose during a maintenance
window.

1. **Back up both configs and the database.**
   ```bash
   sudo cp /etc/chv/controlplane.toml /etc/chv/controlplane.toml.bak
   sudo cp /etc/chv/agent.toml /etc/chv/agent.toml.bak
   ```
2. **User sessions (`user_jwt`, control plane only).** Set the new value in
   `[secrets] user_jwt`, restart the control plane, and accept that all
   existing sessions are invalidated (users log in again). Console and agent
   traffic are unaffected.
3. **Serial console (`console_jwt`, both sides).** Legacy HS256 compatibility
   only (single-host/loopback when no hardened key is configured). Set the
   same new value in both files, then restart the agent and the control plane.
   Any open console URL older than 60 seconds is already expired; no VM is
   interrupted. Managed hardened console/boot-log uses a CP-only Ed25519
   keypair instead: rotate `[secrets] console_ticket_signing_key_path` on the
   control plane together with the matching public
   `console_ticket_verify_key_path` on every agent, restarting both sides; there
   is no overlapping dual-key window, so expect a brief fail-closed cutover
   (see `docs/OPERATIONS.md#console-and-boot-log-ticket-signing-keys-1348`).
4. **Legacy agent token (`agent_auth_token`, compatibility fallback).** Set
   the same new value on the control plane and on agents that still rely on
   the legacy shared-token path. Nodes/agents with a per-node credential do
   not use this value for steady-state authentication, so their per-node
   credentials are unaffected; nodes without a credential need both sides
   updated together and may see a brief window of failed dispatch while one
   side is on the old value. Dispatch errors during the window are retried; no
   desired state is lost.
5. **Per-node agent credentials (#1054).** These are issued and rotated
   automatically; no config file holds the secret.
   - **Rotate one node in isolation:** trigger that node's certificate rotation
     (`RotateNodeCertificate`, normally automatic every 12 h) or re-enroll that
     node. The new credential is committed atomically with the new certificate
     serials and returned once; the agent replaces `node-credential.json` in
     the new identity generation and switches its live authentication state
     immediately. The old credential is revoked in the same store transaction
     (`revoked_reason = "rotated"`), the pooled CP channel for that node is
     evicted, and other nodes are untouched.
   - **Revoke one node immediately:** use the admin-only
     `POST /v1/nodes/revoke-certificate` route (`chvctl node revoke-certificate`).
     Whole-node containment (no `certificate_serial`) denylists the node's
     whole certificate lineage and retires its active per-node credential in
     the same store transaction. Explicit-serial revocation denylists that one
     serial and retires the active credential atomically **only** when the
     serial equals the node's current client or server serial; a
     stale/previous/nonexistent serial leaves the healthy active credential
     untouched. Responses return `revoked_credential_ids` and audit event
     details record `revoked_node_credential_ids` (never the secret). Other
     nodes are unaffected.
   - **Check a node's credential lineage (metadata only; never prints the
     secret):**
     ```bash
     sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
       "SELECT credential_id, node_id, audience, epoch, issued_at, revoked_at, revoked_reason
          FROM node_agent_credentials WHERE node_id = '<NODE_ID>' ORDER BY epoch;"
     ```
   - **If a rotation response was lost:** the control plane may already have
     committed a newer credential while the agent still serves its previous
     identity generation. Control-plane → agent dispatch for that node fails
     closed with a credential mismatch until the agent's rotation retry
     succeeds and commits the new response; the retry remains recoverable via
     the bounded previous-certificate proof. Do not hand-edit the database or
     copy credential files between nodes.
6. **Credential encryption (`credential_encryption`, control plane only).**
   This key has no online rotation: existing ciphertext is only readable with
   the key that wrote it (including per-node agent credential ciphertext).
   Keep the existing `/etc/chv/encryption.key` backed up with the database.
   - **If an original key is available** (lost config, or DB restored onto a
     new host), restore `/etc/chv/encryption.key` with the database, restart
     `chv-controlplane`, and confirm dispatch works. If a node was already
     reissued under a newer key, keep the key that wrote its active credential
     or reissue it again under the final key.
   - **If the key is lost or deliberately rotated**, install a usable key and
     restart `chv-controlplane`. Old S3/NetBox ciphertext becomes unreadable
     and must be re-entered (guest-backup S3 re-entry remains fenced). Old
     active per-node credentials are undecryptable, so dispatch fails closed
     until reissued under the active key: rotate each node's certificate
     (`RotateNodeCertificate`, normally automatic every 12 h) or re-enroll it
     with a fresh bootstrap token. Rotation is preferred and atomically
     replaces the active credential, returns the secret once to the agent, and
     restores dispatch without replacing the node identity. Confirm the active
     epoch with the metadata query above. Enrollment/rotation themselves fail
     closed while no usable key is configured (before consuming a bootstrap
     token or minting certificates). Never delete rows to force fallback and
     never copy credential files between nodes.
   - There is no decrypt/re-encrypt migration tool in this release; see
     [`control-plane-dr.md`](control-plane-dr.md) for restoring the key with
     the database.
   Precedence is `[secrets] credential_encryption` >
   `[secrets] credential_encryption_file` > `CHV_ENCRYPTION_KEY_FILE` >
   `CHV_ENCRYPTION_KEY` (deprecated); do not set more than one to different
   values. `CHV_JWT_SECRET` is never a fallback.
7. **Remove the legacy master only after all purposes are explicit.** Keep
   `jwt_secret` in place until then; removing it while any derived key is
   still in use re-keys that purpose on the next restart.

Multi-host fleets should set explicit matching `console_jwt` and, during any
mixed-version rollout, `agent_auth_token` values on the control plane and its
nodes. Every multi-host enrollment/dispatch also requires a per-node credential;
the control plane refuses to issue identities without its credential
repository, and the agent refuses to start without its persisted credential.

## Verifying

- A bad peer is logged at `warn` when the connection is dropped. Missing or
  wrong agent authentication is also logged at `warn`, but those rejection
  warnings are rate-limited to one per 60 seconds per agent (the next warning
  reports how many were suppressed) so a broken client cannot flood the log.
  Token/credential material is never logged.
- A missing/wrong/revoked/stale per-node credential surfaces to the control
  plane as a gRPC `UNAUTHENTICATED` status on node dispatch or as a fail-closed
  pre-dial error (`NODE_CREDENTIAL_MISSING`, `NODE_CREDENTIAL_REVOKED`,
  `NODE_CREDENTIAL_INVALID`, or an internal `fail-closed` store/decrypt error),
  not as a generic timeout. A missing or unreadable encryption key fails
  issuance before token consumption/certificate minting and fails dispatch
  closed (no legacy fallback for nodes with credential history).
- Audit metadata for authenticated gRPC rows records non-secret evidence:
  `peer_node_id`, `certificate_serial`, `node_credential_id`,
  `node_credential_node`, `node_credential_audience`, and
  `node_credential_epoch` (never the secret). Credential fields are
  **server-derived** from the active credential row keyed by the
  transport-verified `PeerNodeId` for certificate-authenticated mTLS handlers;
  client-supplied `x-chv-node-credential-*` headers are ignored for audit and
  cannot fabricate verified evidence (an anonymous bootstrap-token
  `EnrollNode` row carries no credential evidence).
- To prove fail-closed behavior locally, point a client at the agent socket
  without the metadata headers; it must be rejected before the handler runs.
  Send node A's credential metadata to node B's agent; it must be rejected
  with `UNAUTHENTICATED`. On a node, `node-credential.json` must be a regular
  mode-0600 file inside the live identity generation whose ids match the
  cached node id and `chv:agent:<node_id>` audience.

## Rollback

Restore the backed-up files and restart the affected service. Console and
user-key rollback invalidates tokens minted under the new key (users log in
again; re-open the console). Legacy `agent_auth_token` rollback requires both
sides to be restored before dispatch recovers on compatibility-only nodes.

Per-node credential rollout is additive (migration `0100` creates a new table)
but **downgrade is unsupported**. If you must roll back binaries to a
pre-#1054 build, restore the pre-upgrade configs and identity state as well:
a new agent carrying `node-credential.json` rejects legacy-only requests, and a
new control plane never falls back to the shared token for a node whose
credential was revoked. Do not delete `node_agent_credentials` rows to force a
fallback; re-enroll or rotate the node instead. Credential-encryption rollback
only works if no credential was written under the temporary key; otherwise
stored secrets and per-node credentials must be re-entered/re-issued under the
restored key.
