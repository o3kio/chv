# Multi-host PKI and agent transport (cluster-1.0 / E01)

This runbook covers the credential set and configuration for a
`deployment.topology = multi-host` control plane that dispatches to node agents
over mTLS TCP instead of the single-host Unix socket, plus the independent
migration memory-stream TLS trust domain for Cloud Hypervisor `tcp:` live
migration (ADR-056).

It is the operational counterpart to
[ADR-029](../specs/adr/029-multi-host-dispatch.md). It does not describe the
fabric (ADR-021 / E03), shared storage (ADR-031 / E07), or live migration
(ADR-033 / E09).

**No capability claim.** These credentials make multi-host dispatch work; they
do not qualify the cluster. Qualification is E13.

## 1. Trust model

Four independent CAs / trust domains. They are never interchangeable, and the
control plane refuses to start if the node/migration separation is violated.

```
                     issues at enrollment (private key never leaves the CP)
   node CA  ─────────────────────────────────►  node-client cert  (clientAuth, CN=node id)
      │                                         node-server cert  (serverAuth, DNS SAN=node id, IP SAN)
      │
      │ verifies (public)                        presented to the agent listener
      └──────────────► control plane's [agent_transport.tls].ca_cert_path
                                                    ▲
                                                    │
   CP client CA ──issues────────► cp-client.crt (clientAuth, CN=chv-controlplane-client)
                                                    │
                                                    └─ agent [agent.grpc].client_ca_path
                                                       accepts only this CN

   CP server CA ──issues────────► cp-server.crt (serverAuth, SAN = address agents dial)
                                                    │
                                                    └─ agent [agent].control_plane_ca_cert_path

   migration CA ──issues via CSR─► migration-client.crt (clientAuth, CN/DNS SAN=node id)
       (ADR-056)                   migration-server.crt (serverAuth, CN/DNS SAN=node id,
                                                         exact advertise IPv4 IP SAN)
                                                    │
                                                    └─ agent-local keypairs; CP signs CSRs only
```

| Direction | Verified by | Trust anchor | Certificate | Required properties |
|---|---|---|---|---|
| Agent → control plane (server) | the agent | `[agent].control_plane_ca_cert_path` | `cp-server.crt` | `serverAuth` EKU, SAN covers the dialled name/address |
| Agent → control plane (client) | the control plane | `[tls].client_ca_path` | enrolled managed node-client cert, or the one-time bootstrap-class certificate | chains to the node CA, `clientAuth`, `CN`/first DNS SAN = node id; OU marker `chv-cert-class=managed` or `chv-cert-class=bootstrap` |
| Control plane → agent | the control plane | `[agent_transport.tls].ca_cert_path` | node `serverAuth` cert | chains to the node CA, `serverAuth`, `CN`/first DNS SAN = node id |
| Control plane → agent listener | the agent | `[agent.grpc].client_ca_path` | `cp-client.crt` | `clientAuth`, `CN` = `allowed_client_identity` |
| Migration source → destination (`tcp:` CH memory stream) | Cloud Hypervisor (server leaf) | agent-materialized `tls_dir/ca-cert.pem` | `migration-server.crt` | chains to the dedicated migration CA, `serverAuth`, `CN`/DNS SAN = node id, IP SAN = exact `[migration] advertise_address` |
| Migration destination verifies source (`tcp:` CH memory stream) | Cloud Hypervisor (client leaf) | agent-materialized `tls_dir/ca-cert.pem` | `migration-client.crt` | chains to the dedicated migration CA, `clientAuth`, `CN`/DNS SAN = node id |

`[tls].client_ca_path` is the **node CA**, not the CP client CA: it verifies
the certificates nodes present *to* the control plane. The control plane's own
client identity (`cp-client.crt`) is used outbound and is unrelated to that
field.


Why the node CA must not sign the control-plane server certificate: every node
holds a node CA–signed certificate. If that same CA signed the control-plane
server certificate, any node could mint itself a valid control-plane identity.
The control plane checks this at startup (`multi-host control-plane TLS:`
prefix) and the agent checks it after enrollment.

**Migration TLS trust domain (ADR-056, implemented in #1246; unqualified).**
Native TLS for the Cloud Hypervisor `tcp:` migration memory stream uses the
fourth independent migration CA, separate from the node/CP CAs and from stord
trust. The migration CA private key stays on the control plane
(`[migration] ca_key_path`, mode `0640 root:chv` after role install). Agents
generate migration client/server keypairs locally and submit only CSRs during
enrollment and rotation; those private keys never reach the control plane,
inventory, journals, logs, or CSR/RPC responses. The signed leaves and public
migration CA are persisted in the agent's `{runtime_dir}/identity/<generation>/`
generation (`migration-client.crt`/`.key`, `migration-server.crt`/`.key`,
`migration-ca.crt`, mode `0600`), reported to the CP only as public metadata,
and copied into confined per-migration
`{runtime_dir}/migration-tls/<vm_id>/<migration_id>/<role>/` `0700`/`0600`
snapshots immediately before Cloud Hypervisor use. `unix:` same-node migration
is unchanged and requires no migration TLS material. Qualification still
requires nested-KVM packet-capture evidence and the non-claims in
[`docs/evidence/migration-memory-stream-tls-1246.md`](../evidence/migration-memory-stream-tls-1246.md);
do not treat unit/integration tests as production qualification.

Inventory reports the committed agent identity generation and public certificate
metadata only; preflight requires a non-empty safe generation and exact
public-field equality with one issued identity for that node (prior still-valid
generations allowed). The CP enforces issued-serial uniqueness across nodes
and kinds in its atomic enrollment/rotation checks and transactions (no new
schema migration or DB unique index is added in L3b; a DB-level global unique
index remains an explicit follow-up) and stores append-only public
issued-identity history atomically with enrollment/rotation. A classified
destination runtime TLS handshake failure never counts as source-running proof:
the destination record still parks `NeedsAttention`/`MIGRATION_CUTOVER_UNKNOWN`
and retains standby/tickets, while the destination snapshot may be removed only
after its in-flight receive worker returns; generic post-receive-start failures
retain the snapshot. Source `MIGRATION_TLS_HANDSHAKE_FAILED` requires observed
source-running proof (`vm.counters` 200 after the failed send).

## 2. Generate the credential set

```bash
scripts/gen-multi-host-pki.sh /etc/chv/pki 192.168.122.1 chv-cp.lab
```

Arguments: output directory, the **address agents dial**, optional DNS name.
The script:

- creates `node-ca`, `cp-server-ca`, `cp-client-ca`, and `migration-ca`
  (4096-bit, 10 years by default), plus the two control-plane leaves (27 months
  by default);
- puts the dialled IP (and optional DNS name) in the `cp-server` SAN;
- proves all four CAs are distinct certificates with distinct public keys, that
  neither control-plane certificate verifies against the node or migration CA,
  and that the migration CA key never belongs on an agent;
- refuses to overwrite existing files without `--force`; `--refresh-leaves`
  reissues only the two control-plane leaves from the existing CAs, keeps the
  node/CP/migration CAs byte-identical, and on a legacy PKI that predates
  ADR-056 creates the missing migration CA pair without rotating the existing
  CAs;
- prints the exact configuration snippets for §3 and §4, including `[migration]`.

It never issues node or migration leaf certificates: those are minted by the
control plane at enrollment/rotation and delivered in the enrollment/rotation
response (migration leaves only from agent-local CSRs). Node and migration
private keys stay on the node.

### File placement

| File | Control plane | Agent | Rationale |
|---|---|---|---|
| `node-ca.crt` | yes (`[tls].ca_cert_path`, `[tls].client_ca_path`, `[agent_transport.tls].ca_cert_path`) | no | public; the CP issues with it and verifies agents against it |
| `node-ca.key` | yes (`[tls].ca_key_path`) | **never** | issuer key |
| `cp-server-ca.crt` | no | yes (`[agent].control_plane_ca_cert_path`) | agent's trust anchor for the CP |
| `cp-server.crt` / `cp-server.key` | yes (`[tls].server_*`) | no | the CP's own identity |
| `cp-client-ca.crt` | no | yes (`[agent.grpc].client_ca_path`) | agent verifies the CP client identity |
| `cp-client.crt` / `cp-client.key` | yes (`[agent_transport.tls].client_*`) | no | the CP's dispatch identity |
| `migration-ca.crt` | yes (`[migration].ca_cert_path`) | via enrollment/rotation into the identity generation | public migration memory-stream trust anchor; returned by enrollment/rotation, no manual copy needed |
| `migration-ca.key` | yes (`[migration].ca_key_path`) | **never** | migration memory-stream issuer key; CP-only, never in responses/journals/logs |
| node-client / node-server | no (serial only in the DB) | cache + `{runtime_dir}/identity/` generations | issued at enrollment; rotation commits a new generation |
| migration-client / migration-server | no (public metadata and serials only) | identity generation + per-migration `tls_dir` snapshot | generated locally as keypairs/CSRs; CP signs leaves; address change requires rotation |
| `bootstrap-<node-id>.crt` / `.key` | no | one node only, until enrolled | enrollment bootstrap credential (§3) |

**Generator output vs installed state.** The generator writes into a staging
directory it owns: directory `0750`, private keys `0600`, certificates `0644`
(all `root`). The control plane runs as `User=chv`, so before starting it the
keys must be group-readable by `chv`. `scripts/install.sh --role=control-plane`
installs the final modes; a hand-followed runbook must do the same:

```bash
sudo chown root:chv /etc/chv/pki
sudo chmod 0750 /etc/chv/pki
sudo chown root:chv /etc/chv/pki/*.key /etc/chv/pki/*.crt
sudo chmod 0640 /etc/chv/pki/*.key
sudo chmod 0644 /etc/chv/pki/*.crt
```

The **node-side** bootstrap key is installed `0640 root:chv`, not `0600`: the
agent runs as `chv` and `/etc/chv` is root-owned, so the agent must be able to
read it. `scripts/install.sh --role=node` applies that mode; a hand-copied pair
must match it.

### Enrollment bootstrap credential

The enrollment interceptor is identity-only: the one-time token authorises the
call, but the very first connection still has to present a client certificate
that chains to `[tls].client_ca_path`. The certificate's CN/DNS SAN must equal
the node id the inventory will assert: `EnrollNode` binds the asserted inventory
`node_id` to the mTLS peer before it consumes the token, so a bootstrap
credential for node A cannot enroll node B. Mint one per node on the
control-plane host (it needs `node-ca.key`) and retire it after enrollment:

```bash
scripts/gen-node-bootstrap-cert.sh /etc/chv/pki chv-a /root/chv-bootstrap
# /root/chv-bootstrap/bootstrap-chv-a.{crt,key} -> node as
# /etc/chv/pki/bootstrap-chv-a.{crt,key} (crt 0644, key 0640 root:chv)
```

`scripts/mint-node-bootstrap.sh` is the reproducible wrapper: it calls the
generator, mints the matching one-time token, writes it `0600`, and prints the
exact `bootstrap_tokens` insert for this control plane. It and the two
generators ship under `scripts/` in `v0.4.0-rc.19+` release tarballs, so a
repository checkout is not required:

```bash
scripts/mint-node-bootstrap.sh /etc/chv/pki chv-a /root/chv-a-bootstrap
```

For a **fresh** node this pair is what makes legacy token-only enrollment work
as shipped. The control plane returns the long-lived node-client/node-server
identities in the enrollment response and the agent prefers them; delete the
bootstrap pair once enrollment completes (the agent logs the enrolled identity
and the control plane reports `TenantReady`). There is no operator
`enroll-node` command: enrollment is agent-driven when `chv-agent` starts with
the bootstrap pair and token in place. A node that already has a valid enrolled
identity does not need a bootstrap pair.

**Online invitation / join-token paths (#1350).** The supported add-host path
no longer requires minting these files by hand on the control-plane host:

- **WebUI admin Add host:** creates a node-bound invitation and short-lived
  bootstrap-class certificate (clientAuth only, OU `chv-cert-class=bootstrap`),
  returns a one-time strict JSON `chv-join-<node-id>.chvjoin` bundle, and
  retires the token + bootstrap serial synchronously on cancel/expiry. The
  bundle is consumed by the shipped `chv-node-join` helper via
  `install.sh --role=node --join-bundle <path>`. The helper validates/stages
  the bundle before any host mutation; the agent then enrolls over mTLS +
  token `EnrollNode`.
- **CLI join token:** `chvctl node join-token create|list|revoke` mints an
  enrollment-only `chv_jtok_…` token (SHA-256 at rest, one-time display,
  default 30m/max 1h TTL, `max_uses <= 1000`, optional node binding) and prints
  a one-liner that prompts for the token, verifies CP TLS against a pinned CA
  fingerprint, verifies `/install-node.sh`'s checksum, generates node keypairs
  locally, calls public `GetEnrollmentTrust` then token-only `JoinNode` with
  CSRs, and stages the resulting managed identity generation. The CP never
  sees node private keys on this path.

Both paths are fresh-host-only and do not rewrite an existing control plane or
restart cluster services. Joined nodes are configured with
`console_enabled = false`, omit `jwt.secret`, and never materialize it; the
legacy serial-console listener and shared-secret fallback are unavailable, and
the managed console stays unavailable until the operator configures
`[secrets] console_ticket_verify_key_path` (the hardened EdDSA RPC path;
ADR-029 §6.1). Managed certificates carry OU `chv-cert-class=managed` and are
the only class accepted for steady-state, rotation, and report RPCs.
Bootstrap-class certificates are accepted only for `EnrollNode`; unmarked
legacy certificates remain accepted only while the explicit compatibility gate
`CHV_STRICT_NODE_CERT_CLASS` is unset/false. Setting that gate rejects unmarked
leaves everywhere. Replay of a consumed invitation/bootstrap/join token is
refused fail-closed; create a fresh token/invitation to retry.


## 3. Control plane configuration

```toml
deployment.topology = "multi-host"

[tls]
server_cert_path = "/etc/chv/pki/cp-server.crt"
server_key_path  = "/etc/chv/pki/cp-server.key"
client_ca_path   = "/etc/chv/pki/node-ca.crt"         # verifies node client certs (incl. bootstrap)
ca_cert_path     = "/etc/chv/pki/node-ca.crt"         # issues node identities
ca_key_path      = "/etc/chv/pki/node-ca.key"

[agent_transport]
mode = "tcp"            # "auto" follows the persisted transport; a non-TCP row is refused
[agent_transport.tls]
client_cert_path = "/etc/chv/pki/cp-client.crt"
client_key_path  = "/etc/chv/pki/cp-client.key"
ca_cert_path     = "/etc/chv/pki/node-ca.crt"         # verifies agent node-server certs

# Online add-host / join-token enrollment (#1350). Optional: if absent or
# unreadable, the control plane still starts and reports enrollment capability
# unavailable with a reason. The gRPC URL is what nodes dial; the installer
# base URL is the HTTPS edge serving /install-node.sh.
[node_enrollment]
public_url = "https://192.168.122.12:8443"
installer_base_url = "https://192.168.122.12"
cp_server_ca_cert_path = "/etc/chv/pki/cp-server-ca.crt"
cp_client_ca_cert_path = "/etc/chv/pki/cp-client-ca.crt"
# The node CA public cert is read from [tls].ca_cert_path.
```

Startup refuses, with an error naming the field and ADR-029, when:

| Condition | Message prefix |
|---|---|
| `CHV_ALLOW_INSECURE=1` on a multi-host control plane | `CHV_ALLOW_INSECURE` / ADR-029 §1 |
| `server_cert_path`, `server_key_path`, or `client_ca_path` missing | `multi-host TLS required` / `multi-host mTLS required` |
| `ca_cert_path` / `ca_key_path` missing (no issuer) | `multi-host node CA required` |
| server certificate lacks an IP SAN for `grpc_bind`, or lacks a non-loopback SAN on a wildcard bind | `multi-host control-plane TLS:` |
| server certificate lacks `serverAuth` EKU | `multi-host control-plane TLS:` |
| server certificate is or chains to the node CA | `multi-host control-plane TLS:` |
| `[agent_transport.tls]` missing or partial | `[agent_transport.tls] requires …` |
| `agent_transport.mode = "unix"` | `agent_transport.mode = unix` |
| `[migration] ca_cert_path`/`ca_key_path` only one set | `[migration] ca_cert_path is set without ca_key_path` (or the reverse) |
| migration CA PEM unreadable/malformed, not a CA, key mismatch, or same cert/key as node CA | startup error naming `[migration] ca_cert_path`/`ca_key_path` and migration/node CA separation |

The all-in-one installer (`scripts/install.sh` with the default role) generates
a **single-host** certificate set (`DNS:localhost`, one CA for everything). It
cannot be reused for multi-host; the startup gate above rejects it by design.
The multi-host role install generates this section automatically. A repository
checkout runs `./scripts/install.sh`; an extracted `v0.4.0-rc.19+` tarball has
`install.sh` at the root and the helpers under `./scripts/`:

```bash
# repository checkout
INSTALL=./scripts/install.sh
# extracted v0.4.0-rc.19+ tarball
INSTALL=./install.sh

sudo "$INSTALL" --role=control-plane \
  --control-plane-address 192.168.122.12 \
  --control-plane-dns chv-cp.lab
```

It writes `${CHV_CONFIG_DIR}/pki` with `scripts/gen-multi-host-pki.sh`, writes
`controlplane.toml` with the keys above (including `[migration]` CA paths),
applies migrations, seeds the admin user, and prints the per-node enrollment
commands. Rerunning it reuses an existing complete PKI instead of rotating the
node CA; a legacy PKI missing only `migration-ca.crt`/`.key` gains that pair
without rotating existing CAs. It does not configure `[migration] network_cidr`
or agent `[migration] advertise_address` — set those explicitly for your
exclusive migration segment before enabling `tcp:` migration. Release tarballs from
`v0.4.0-rc.19` onward carry `gen-multi-host-pki.sh`,
`gen-node-bootstrap-cert.sh`, and `mint-node-bootstrap.sh` under `scripts/`, so
the tarball layout is fully supported; the three-node qualification lane is
still pending.

The same role install brings up the nginx TLS edge (D7): the generated
`/etc/chv/certs/edge.crt` is signed by `cp-server-ca.crt`, so browsers and
`curl` verifying `https://<control-plane>/` trust
`/etc/chv/pki/cp-server-ca.crt` (or the issuer of an operator-supplied
`INSTALL_CHV_TLS_CERT`/`INSTALL_CHV_TLS_KEY` certificate). That is the same
CA nodes pin as `control_plane_ca_cert_path`, distinct from the single-host
all-in-one `/etc/chv/certs/ca.crt`.

## 4. Agent configuration

`/etc/chv/agent.toml` *is* the agent table, so these keys are top-level
(`[agent.grpc]` is the only nested section):

```toml
deployment.topology = "multi-host"

control_plane_addr = "https://192.168.122.1:8443"
control_plane_ca_cert_path = "/etc/chv/pki/cp-server-ca.crt"

# Fresh node only: the one-time enrollment bootstrap identity. Remove after
# enrollment; the cached enrolled identity takes precedence afterwards.
tls_cert_path = "/etc/chv/pki/bootstrap-chv-a.crt"
tls_key_path  = "/etc/chv/pki/bootstrap-chv-a.key"

[agent.grpc]
bind = "0.0.0.0:9443"
allow_wildcard_bind = true            # required for a wildcard bind (ADR-029 §2.2)
advertise_addr = "192.168.122.11"    # the unicast address the CP dials
port = 9443
client_ca_path = "/etc/chv/pki/cp-client-ca.crt"
allowed_client_identity = "chv-controlplane-client"

[migration]
# ADR-056: canonical unicast IPv4 the CH migration receiver binds and reports.
# Must be inside CP [migration] network_cidr and differ from the management
# address; the CP signs this exact IPv4 into the migration server leaf IP SAN.
# Changing it requires a migration identity rotation (re-enroll/rotate).
advertise_address = "10.44.0.11"
```

`scripts/install.sh --role=node` writes this file from the operator-supplied
`--control-plane-url`, `--node-id`, `--advertise-addr`, bootstrap pair, and the
two public CP CA certificates. It never mints a certificate on the node: the
node CA private key must stay on the control-plane host. Join-bundle/join-token
role installs write `console_enabled = false`, omit `jwt_secret` entirely, and
rely on the helper-staged identity generation; without a configured
`console_ticket_verify_key_path` the console reports typed
`CONSOLE_UNAVAILABLE` and no `console.rpc-v1` capability rather than loading a
shared symmetric secret.

The agent refuses to start when:

| Condition | Why |
|---|---|
| `control_plane_ca_cert_path` missing | the control-plane server certificate could not be verified (ADR-029 §3) |
| `security.allow_insecure_agent_auth = true` | the bypass is single-host development only |
| `CHV_ALLOW_INSECURE=1` (any build) | the peer-identity bypass is refused in multi-host |
| the configured control-plane CA is the enrolled node CA | a node cert holder could impersonate the CP |
| the listener cannot resolve a node-server identity | it must never fall back to a Unix-only posture |
| `[agent.grpc].cert_path` or `key_path` is set | only the managed identity can be rotated and revoked by the control plane |
| `allowed_client_identity` equals this node's own id | a node must not authenticate as the control plane |
| a TCP bind is a wildcard without `allow_wildcard_bind` | accidental exposure (ADR-029 §2.2) |
| the persisted per-node agent credential is missing/malformed (multi-host, non-dev) | multi-host dispatch requires a #1054 node-bound credential; legacy shared-token fallback is refused |
| `[migration] advertise_address` is absent/non-IPv4/non-unicast | migration TLS server issuance/preflight cannot bind the exact address; `tcp:` migration is refused fail-closed |

The node-server certificate used by the listener is always the **managed
enrolled node-server identity**. Enrollment publishes the complete
node-client/node-server/CA set plus the per-node agent credential
(`node-credential.json`, mode `0600`, schema 1) as a managed generation under
`{runtime_dir}/identity/<generation>/` (`client.crt`, `client.key`, `ca.crt`,
`server.crt`, `server.key`, `node-credential.json`, plus when the CP has a
migration CA configured: `migration-client.crt`, `migration-client.key`,
`migration-server.crt`, `migration-server.key`, `migration-ca.crt`, and
`enrollment.json`)
and commits it with the `identity/current` pointer replace that rotation uses;
startup completes that commit if a crash lands before the replace. Startup
adoption and every rotation write the same layout. `cache.json` records only
the path to the credential, never its secret; the agent rejects a credential
file that is not a regular file mode `0600` or whose node id/audience does not
match this node. A fresh enrollment therefore supersedes
any older generation atomically: the previous generation is demoted to
`identity/previous`, never left able to outrank the newly issued identity. If a
crash lands between the generation rename and that pointer replace, startup
finishes the enrollment by repointing `identity/current` at the generation whose
`enrollment.json` matches the durable marker (see below). The
pre-generation flat files (`agent.crt`, `agent.key`, `ca.crt`,
`agent-server.crt`, `agent-server.key`) are **read-only legacy fallback**
material; the agent no longer writes them. `[agent.grpc].cert_path` /
`key_path` are **refused at startup**: an operator-supplied pair cannot be
rotated or revoked by the control plane, so the listener could keep serving a
certificate the control plane believes it retired. Remove those keys; the
enrolled identity is used automatically. Automatic rotation therefore applies
only to managed identities.

Rotation is atomic and generation-based. The agent writes the complete candidate
set into a private staging directory (`0700`, files `0644`/`0600`), fsyncs every
file and the directory, validates the client rustls config (PEM shapes, key/cert
match, usable CA) and validates the node-server pair through the same
`TcpListenerConfig` parser the listener uses, renames staging to a new
generation, fsyncs the parent, and only then atomically replaces
`identity/current` (temp file + fsync + rename + directory fsync). For a
rotation — and for switching the identity a running listener serves — that
pointer replace is the single commit point:

- a failure before it leaves the live generation and the cached paths untouched;
  an incomplete staging directory is never selected;
- the previous generation is retained as last-known-good and recorded in
  `identity/previous` before the commit, never overwritten by a later rotation;
- the cache is rewritten only after the pointer commit. The committed pointer is
  authoritative: if the cache save fails, the agent keeps serving the newly
  committed generation (rolling the pointer back would make the running
  listener disagree with the durable identity), logs a warning, and the next
  startup repairs the cache from `identity/current`;
- on a normal start or rotation recovery the agent resolves `current` →
  `previous` → newest valid generation → a valid legacy flat cache identity,
  revalidating the material,
  rewrites the cache when the resolved paths differ (including a
  `generation: None` legacy/cached fallback), and never infers
  `enrollment_complete` from those files. A corrupted pointer or a partially
  deleted generation therefore falls back instead of bricking the node (the
  enrollment-written flat files are the final last-known-good fallback).
- older generations are pruned only after the cache durably records the new
  current generation. Pruning keeps `current` and `previous` (and therefore
  never deletes the last-known-good fallback), removes staging/discard
  leftovers, and fsyncs the identity directory after every removal so a
  reported deletion survives a power loss.

After a successful commit the already-bound listener reloads the validated
`TcpListenerConfig` in-process on the next tick (no rebind). If the reload
channel is gone or the committed pair does not parse, the agent logs the failure
and keeps serving the previous identity; the committed generation still applies
on the next restart.

Enrollment uses the same machinery plus a durable intent marker
(`identity/.enrollment-in-progress`, written before the generation is staged)
and a self-describing `enrollment.json` inside the generation (node id, issued
client/server serials, enrollment id, timestamp). For enrollment, the durable
marker plus a complete generation whose `enrollment.json` matches it is the
commit evidence; the atomic pointer replace is still what makes that generation
the serving identity.

On startup the marker makes the agent search for a complete, validated
generation whose `enrollment.json` enrollment id **and** node id match the
marker. A matching generation is adopted even when `identity/current` does not
name it — the crash window between the generation rename and the pointer
replace, where the control plane has already consumed the one-time token and
re-enrolling would fail. Finalization first atomically repoints
`identity/current` at that generation (recording the prior current in
`identity/previous`) and only then saves the cache and clears the marker. If
the repoint or cache save fails, the marker remains and the next startup retries.
A pointerless generation whose enrollment id or node id differs, that has no
`enrollment.json`, or that does not validate is never adopted. This pointerless
path is enrollment-only: normal startup and rotation still prefer a valid
`current`/`previous`, and never let a pointerless generation silently replace a
valid current for rotation. A marker with no matching generation, or no marker
at all, takes the normal enrollment path. The agent deliberately does **not**
finalize from a pre-existing generation without a marker: an operator who
deletes only the cache must re-enroll, not silently adopt an old identity.

There is one residual window that cannot be closed with local durable state: if
the process dies after the control plane has issued (and consumed the token for)
the identity but before the local marker is written, nothing on the node records
that an enrollment was in flight. The next startup sees no marker and attempts a
new enrollment, which fails because the token is single-use. Recovery is a fresh
bootstrap token (the same path as any failed enrollment). The window is
bounded to the time between receiving the response and writing the marker.

## 5. Enrollment sequence

The legacy manual sequence is below. For a fresh node, prefer the online
WebUI Add host invitation or `chvctl node join-token create` one-liner above;
both terminate in the same managed enrollment commit (`EnrollNode` or
token-only CSR `JoinNode`) and never require the control plane to restart.

1. Start the control plane with §3 and an empty database (`--role=control-plane`
   does this and leaves the API healthy).
2. Mint a one-time bootstrap token and place it on the node as
   `/etc/chv/bootstrap.token` (owner `root:chv`, mode `0640`). The token is
   stored as a SHA-256 hash in `bootstrap_tokens`; see
   [`docs/DEPLOYMENT.md`](../DEPLOYMENT.md) §10 for the exact insert.
   `scripts/mint-node-bootstrap.sh` mints the credential from step 3 and prints
   that insert; it is the supported path.
3. Mint that node's enrollment bootstrap credential (§2) and place the pair on
   the node. This is the client certificate the first connection presents; the
   token is what authorises it. `scripts/install.sh --role=node` installs the
   pair with `crt 0644` and `key 0640 root:chv`. It stages the credential, CA,
   and token inputs under a root-only `/run` directory and validates them,
   together with the JWT input read into memory, before any `--wipe` teardown;
   `openssl` must therefore already be installed on the node before the
   installer's dependency step runs.
4. Start the agent with §4 (`--role=node` also starts it). It dials
   `control_plane_addr` (override the default `https://127.0.0.1:8443` for a
   remote CP), verifies the CP server certificate against
   `control_plane_ca_cert_path`, enrolls, and receives the node-client and
   node-server identities plus the per-node agent credential (#1054), which it
   persists only inside the new mode-0600 identity generation. Delete the
   bootstrap pair after the node reports `TenantReady`.
4a. When the control plane has a migration CA configured, the agent's
   enrollment request includes locally generated migration client/server CSRs
   (never private keys). The CP validates the authenticated node id and
   reported migration advertise address, ignores CSR-requested SAN/EKU/CA
   fields, signs fixed node-id/EKU templates with the migration CA, records the
   public serials atomically with enrollment, and returns the migration identity
   in the enrollment response for the agent to validate and publish in its
   identity generation. The migration CA key never leaves the CP.
5. The control plane first binds the inventory's asserted `node_id` to the mTLS
   peer identity. A bootstrap credential whose CN/DNS SAN is a different node id
   is refused with `PermissionDenied` **before** the token is consumed, so the
   same one-time token remains usable for the correct node.
6. The control plane validates the advertisement **before** issuing anything. A
   multi-host control plane refuses a node that advertises `unix` or no
   advertisement at all with `NODE_ENDPOINT_INVALID:` — nothing is enrolled and
   the bootstrap token is not consumed. The periodic inventory ingest applies
   the same Unix refusal under `deployment.topology = multi-host`, before it
   writes the node or inventory row.
7. Dispatch resolves the endpoint through one resolver (`node_endpoint.rs`):
   the persisted transport decides, the operator's `mode` refuses a
   contradiction, a persisted `unix` row is refused under a multi-host topology
   even with `mode = "auto"`, and an incomplete TCP advertisement is refused
   rather than downgraded to a socket.

Verify:

```bash
# The control plane sees the node as tcp with a learned address/port.
chvctl node list           # status must be TenantReady before placement
# The agent listener answers only the control-plane identity. The node-server
# certificate's first DNS SAN is the node id, so verify against that name.
openssl s_client -connect 192.168.122.11:9443 \
  -cert cp-client.crt -key cp-client.key -CAfile node-ca.crt \
  -servername chv-a -verify_hostname chv-a </dev/null 2>/dev/null | head -1
```

## 6. Rotation and revocation

| Credential | Mechanism | Operator action |
|---|---|---|
| node-client / node-server | automatic, every 12 h (`rotate_certificate_serials` CAS + denylist) | none; a successful rotation advances `agent_endpoint_generation` and atomically publishes a new identity generation, then the live listener reloads in-process. A failed rotation before the commit leaves the previous generation live and the cache unchanged; a cache-save failure after the commit keeps the new generation authoritative and is repaired at startup |
| migration-client / migration-server | automatic with node certificate rotation (agent-local CSRs; CP records migration serials atomically with node serials) | none for the same advertised address. After changing `[migration] advertise_address`, the server leaf IP SAN no longer matches, so preflight refuses `MIGRATION_TLS_TRUST_MISMATCH` until the node re-enrolls or rotates its migration identity to obtain a leaf with the new IP SAN. In-flight migrations keep their pinned snapshot across rotation; new preflight uses the new generation |
| per-node agent credential | automatic with node certificate rotation or re-enrollment (#1054) | none; the control plane commits the fresh node/audience-bound credential atomically with the rotated serials, returns the secret once, revokes the previous epoch, and evicts only that node's pooled channel; the agent publishes it in the new identity generation (`node-credential.json`, `0600`) and switches live auth immediately. A revoked node's active credential never falls back to the legacy shared token |
| control-plane server certificate | manual | change `--control-plane-address`/`--control-plane-dns` and rerun: the installer detects a stale SAN and reissues the leaf from the existing CA; otherwise replace `server_cert_path`/`server_key_path`, restart; agents verify on reconnect |
| control-plane client identity | manual | replace `[agent_transport.tls].client_*`, restart; a node listener accepts the new CN-identical certificate without a config change |
| node CA | out of scope for v1 | re-enrollment |
| control-plane CAs | out of scope for v1 | re-enrollment |
| migration CA | out of scope for v1 | rotate/re-enroll all nodes and retire the old trust domain; agents accept only the CP-provided current migration CA |

**Rotation proof after a lost response.** Rotation still commits with a
compare-and-swap on the node's **current** client serial, and only the current
serial can win that CAS. Because a rotation whose response was lost leaves the
agent serving the previously issued certificate while the store already records
the newly minted serial, the control plane also accepts proof of possession from
the **immediately previous** issued serial (one predecessor, never a longer
history or a containment table). That recovery proof is deliberately not
standing authority:

- It is accepted only while `nodes.previous_certificate_proof_expires_at` is in
  the future. Every rotation stamps the displaced serial with a 24 h window (two
  12 h rotation intervals), long enough for the agent's retry loop and the next
  scheduled rotation, short enough that a stolen superseded certificate stops
  working quickly.
- A successful predecessor rotation **consumes** the predecessor. The live
  credential that rotation displaced becomes the next predecessor, so the
  legitimate current holder can still rotate instead of being locked out, while
  the superseded serial itself cannot be replayed or used to mint again.

After the window only the current serial can rotate; a node that lost both the
response and the window recovers by re-enrollment. Re-enrollment clears the
predecessor and its window: an identity from an older enrollment can never
satisfy rotation proof. A denylisted presented serial — current or previous —
is refused.

Revoking a node's identities (`revoke_node_identities`) denylists **every
serial ever issued to the node** in one transaction: both current
node-client/node-server serials, the bounded previous serials when a rotation
recorded them (they are valid rotation proof, so leaving them live would let a
stolen predecessor rotate), and every superseded generation in the append-only
`node_certificate_issued_serials` history (written by enrollment and each
successful rotation, and never deleted by re-enrollment). The same containment
transaction also retires that node's active per-node agent credential rows
(#1054; other nodes are untouched), and the BFF records the revoked credential
ids in the response (`revoked_credential_ids`) and audit event details
(`revoked_node_credential_ids`). The set is deduplicated and inserted once.
The BFF default (`chvctl node revoke-certificate <id>`, no
`certificate_serial`) uses that containment form and emits one audit event per
newly denied serial; an explicit `certificate_serial` keeps single-serial
semantics for retiring a stale leaf and retires the node's active per-node
credential atomically in the same transaction only when that serial equals the
node's current client or server serial. A stale/previous/nonexistent serial
denylists only that serial and leaves the healthy active credential intact.
After a containment revocation:

- every steady-state RPC from either presented leaf is refused;
- `resolve_node_endpoint` refuses before dialling with
  `NODE_IDENTITY_REVOKED:` and no serial in the message, so every CP→agent path
  fails closed (not only the handshake);
- the control plane's TCP dispatch also checks the leaf the agent **actually
  presented** at connect and again on **every pooled-channel reuse**
  (`node_client::connect_tcp` / `node_client_pool`). A denylisted presented
  serial aborts the connection with `NODE_IDENTITY_REVOKED:`; a pooled channel
  opened before the revocation is evicted and refused, and an unreadable
  denylist fails closed. A TCP pool with no revocation repository refuses to
  connect at all;
- installing a newer endpoint generation evicts every older generation for the
  node, so an address rotation or certificate rotation leaves one pooled
  channel (the breaker remains node-keyed);
- migration serials (client/server) are recorded in the same append-only
  issuance history as node serials and checked by `tcp:` migration preflight;
  revocation/default containment denylists every migration serial ever issued
  to the node, and unissued or revoked migration serials refuse
  `MIGRATION_TLS_TRUST_MISMATCH` before journaling;
- control-plane startup validates `[agent_transport.tls]`: all three files are
  read, the node CA must parse as a CA, and building the rustls client config
  proves the key matches the certificate. The client leaf's subject CN must
  be exactly `chv-controlplane-client` and its EKU must include `clientAuth`;
  a matching DNS SAN without that CN is refused at startup (the agent's CN
  allowlist would refuse the certificate on every dispatch anyway); bad
  material stops startup instead of failing per dispatch;
- the agent refuses an `[agent.grpc].client_ca_path` whose first certificate
  DER equals the enrolled node CA (`cache.ca_path`, falling back to
  `[agent].ca_cert_path`), because trusting the node CA as the control-plane
  client CA would let any node certificate authenticate as the control plane;
- placement excludes the node entirely, and node list/detail reports
  `identity_revoked: true` with `schedulable: false`. The BFF rebuilds those
  derived projections from current rows and the denylist on every request and
  invalidates its `nodes:`/`overview` entries on revocation, so the next read
  observes the committed revocation (there is no cached response body and no
  refresh-interval-sized stale window on the list/detail surface);
- automatic rotation cannot recover the node: the control plane refuses to
  exchange a revoked serial, so the agent keeps serving its last committed
  (revoked) generation. Containment is the control-plane refusal above, not the
  agent discarding its private key;
- a restart does not clear the state. Startup recovers `identity/current` (or
  `previous`/the newest valid generation, rewriting the cache) and loads the
  same revoked identity; only re-enrollment with a fresh bootstrap token issues
  new material. A partial generation is never selected. Normal recovery falls
  back from `current`/`previous` to the newest complete generation and rewrites
  the cache; enrollment finalization is the only path that consults the
  durable marker, and it additionally requires the candidate's
  `enrollment.json` to match that marker before repointing `current`.

**Presented-leaf check, not serial-equality pinning.** The control plane does
not require the presented node-server serial to equal the recorded
`server_certificate_serial`; it requires the presented serial not to be
denylisted. A superseded but never-revoked leaf therefore remains usable until
it expires. This is why containment revokes **every serial ever issued to the
node** (the BFF default), and why a stale leaf must be retired explicitly with
`--certificate-serial`. Strict equality pinning is not claimed.

**Retention and upgrade residual.** `node_certificate_issued_serials` is
append-only and retained indefinitely today — in every case longer than the
~90-day certificate lifetime. No code prunes it. Migration 0078 backfills only
the active client/server and previous serials that an upgraded install still
records; serials displaced by two or more rotations before the upgrade are not
recoverable and remain a residual exposure until they expire (see
[`node-certificate-compromise.md`](node-certificate-compromise.md) §5).

Recovery is re-enrollment with a fresh one-time bootstrap token. Enrollment is
the one path that admits a revoked certificate (the interceptor's `Skip`
policy): the token authorises it, the peer identity must still match the
asserted node id, and the old denylist rows remain. Removal is `E02` and
additionally tombstones the row.

The rotation contract is covered by:

- `cargo test -p chv-agent-core agent_server::tests::tcp_listener_reload_presents_the_rotated_serial_without_restart`
  — the already-bound listener presents the rotated leaf serial without a
  restart, and a malformed replacement is rejected while the old identity keeps
  serving.
- `cargo test -p chv-controlplane-store test_rotation_bumps_agent_endpoint_generation_for_pool_fencing`
  — a successful rotation advances `agent_endpoint_generation` by exactly one,
  which is the client-pool key the next dispatch resolves.
  `cargo test -p chv-controlplane-service rotation_changes_the_pool_key_the_next_dispatch_resolves`
  proves `resolve_node_endpoint` returns the bumped key.
- `cargo test -p chv-controlplane-store test_stale_rotation_does_not_bump_agent_endpoint_generation`
  — a stale compare-and-swap consumes no generation.
- `cargo test -p chv-controlplane-store test_revoke_node_identities_revokes_both_and_is_idempotent`
  — one call denylists both current serials; a retry reports `already_revoked`.
  `test_revoke_node_identities_includes_the_bounded_previous_serials` proves the
  predecessor serials are denylisted too (they are valid rotation proof), and
  `test_default_revocation_denies_every_historical_generation_once` proves
  superseded rotation generations from `node_certificate_issued_serials` are
  included, deduplicated, and idempotent.
  `revoked_identity_is_not_a_placement_target` pins placement exclusion.
- `cargo test -p chv-controlplane-service revoked_current_identity_is_refused_before_dialling`
  — dispatch refuses either revoked current serial with
  `NODE_IDENTITY_REVOKED:` before dialling.
- `cargo test -p chv-controlplane-service node_client_pool::tests::a_denylisted_node_server_leaf_is_refused_at_connect`
  and `a_pooled_channel_is_evicted_and_refused_after_its_serial_is_denylisted`
  — the presented leaf is checked at connect and a channel pooled before a
  revocation is evicted and refused on reuse; `a_live_node_server_leaf_connects_and_pools`
  covers reuse of a live leaf; `an_unreadable_denylist_fails_the_connect_closed`
  and `tcp_endpoint_without_a_revocation_repository_is_refused` pin fail-closed.
- `cargo test -p chv-controlplane-service node_client_pool::tests::installing_a_newer_generation_leaves_exactly_one_entry_for_the_node`
  and `stale_generation_is_discarded_in_favour_of_the_newer_one` — one pooled
  generation per node, with a stale late connect discarded.
- `cargo test -p chv-controlplane-service dispatch_tls::tests` — CP startup
  validates the dispatch identity (CA shape, key/cert match, exact subject CN,
  EKU); a matching DNS SAN with a different CN is refused.
- `cargo test -p chv-agent agent_refuses_the_node_ca_as_client_ca_even_reencoded`
  (plus `agent_accepts_a_distinct_client_ca` and
  `agent_refuses_an_unparseable_client_ca_as_fatal`) — the agent refuses the
  node CA as `client_ca_path`, including a re-encoded PEM of the same DER.
- `cargo test -p chv-agent rotation_write_failure_at_every_file_leaves_files_cache_and_restart_identity_untouched`
  injects a failure at each of the staged writes and proves the live
  files, the cache, and a simulated restart's listener identity are unchanged;
  `cache_save_failure_after_pointer_commit_keeps_the_new_generation` pins the
  committed pointer as authoritative (the new generation survives a failed cache
  save and the next startup agrees with the control plane's serial);
  `crash_after_pointer_commit_before_cache_save_recovers_the_new_generation`
  covers the same window as a crash;
  `publish_failure_before_commit_keeps_the_old_identity_and_the_next_rotation_succeeds`
  proves a pre-commit failure leaves the old identity serving and the next
  rotation (`previous` serial in the control-plane representation) still
  succeeds; `damaged_current_generation_falls_back_to_the_previous_one` proves a
  partial generation or corrupted pointer never wins;
  `rotation_publishes_a_complete_generation_and_never_overwrites_live_files`
  pins the generation layout; `explicit_listener_identity_override_is_refused_before_binding`
  pins the removed `[agent.grpc].cert_path`/`key_path` override.
- `cargo test -p chv-agent re_enrollment_publishes_a_generation_that_outranks_the_old_identity`
  and `cache_only_delete_without_a_marker_does_not_finalize_an_old_generation`
  pin enrollment as an atomic generation that supersedes the old one (two
  restarts resolve the newly issued client/server serials) while a cache-only
  delete still re-enrolls. `crash_after_the_response_before_the_marker_leaves_a_normal_enrollment`,
  `crash_after_marker_before_generation_commit_does_not_finalize`,
  `crash_after_generation_rename_before_pointer_is_finalized_and_repoints_current`
  (a complete orphaned generation is adopted, `identity/current` is repointed,
  the cache records the enrollment, the marker is cleared, and a second restart
  stays on it),
  `cache_save_failure_is_reported_and_finalized_at_startup`, and
  `cache_saved_before_marker_clear_finalizes_idempotently` cover the enrollment
  crash windows. `enrollment_finalize_refuses_a_pointerless_generation_with_a_different_node_id`
  and `enrollment_finalize_refuses_a_pointerless_generation_without_enrollment_metadata`
  pin that an orphaned generation is never adopted without a matching enrollment
  and node id. `recover_identity_layout_persists_a_generation_none_fallback`
  proves resolved fallback paths are persisted without inferring enrollment;
  `prune_keeps_current_and_previous_and_removes_staging_and_discard` pins the
  bounded retention and durable leftover removal.
- `cargo test -p chv-controlplane-store test_rotation_by_the_previous_serial_consumes_it_and_promotes_the_current`,
  `test_rotation_refuses_a_previous_serial_after_the_recovery_window`,
  `test_rotation_refuses_a_previous_serial_without_a_window`,
  `test_rotation_rejects_a_previous_serial_that_is_not_the_predecessor`,
  `test_rotation_refuses_a_revoked_previous_serial`, and
  `test_re_enrollment_clears_the_previous_serial_fallback` pin the single-use,
  time-bounded previous-serial proof. `cargo test -p chv-controlplane-service test_rotate_certificate_accepts_the_immediately_previous_serial`,
  `test_superseded_predecessor_is_single_use_and_cannot_lock_out_the_current_credential`,
  and `test_rotate_certificate_rejects_a_previous_serial_after_the_recovery_window`
  prove the service recovers one lost response, refuses a replay, keeps the
  displaced current credential able to rotate, and refuses an expired or older
  predecessor.
- The BFF router tests live in the control-plane crate:
  `revoke_certificate_default_denylists_all_identities_and_audits_each_new_serial`,
  `revoke_certificate_default_includes_superseded_generations`,
  `revoke_certificate_explicit_serial_keeps_the_other_identity_live`, and
  `node_list_flags_a_revoked_identity_as_unschedulable` pin history
  containment, single-serial override, one audit event per newly denied serial,
  idempotent retry, and `identity_revoked`/`schedulable: false`.
  `node_list_reflects_a_revocation_immediately_and_invalidates_cached_views`
  warms the list/overview cache, revokes, and proves the very next list read is
  `identity_revoked: true`/`schedulable: false` with those entries invalidated
  and the retry idempotent;
  `node_list_reruns_the_health_projection_after_a_d_cl3_boundary` ages the
  heartbeat past 15 s/30 s and proves the next read renders
  `suspect`/`unreachable`, never a cached `healthy`.

## 7. Failure modes

| Symptom | Cause | Fix |
|---|---|---|
| `multi-host control-plane TLS: … no IP SAN for grpc_bind` | certificate has only `DNS:localhost` (installer default) | regenerate with the dialled IP |
| `multi-host control-plane TLS: … must chain to a dedicated control-plane server CA` | server certificate signed by the node CA | sign it with `cp-server-ca` |
| agent: `certificate verify failed` / `InvalidCertificate(NotValidForName)` | `control_plane_addr` host is not a SAN | add the DNS name or dial the address in the SAN |
| agent: `control plane unavailable: transport error` on a fresh node | no enrollment identity yet, or the bootstrap credential does not chain to `[tls].client_ca_path` | mint/install the bootstrap pair (§2); confirm `client_ca_path` is `node-ca.crt` |
| agent: `requires a node-server identity` after a failed enrollment | the enrollment never completed, so no node-server cert was cached | fix the transport/auth failure above; do not hand-create a listener certificate |
| control plane: `mTLS dial … failed` | wrong port, agent not listening, or client certificate rejected | check `[agent.grpc].bind`/`advertise_addr`, and that `cp-client.crt` chains to the agent's `client_ca_path` |
| `NODE_ENDPOINT_INVALID: … advertisement is incomplete` | node advertised tcp without address/port | set `[agent.grpc].advertise_addr` and `port`; re-enroll |
| `NODE_ENDPOINT_INVALID: … advertises unix` in a multi-host fleet | the agent was configured single-host | set `deployment.topology = "multi-host"` and `[agent.grpc]` |
| `NODE_ENDPOINT_INVALID: node … has persisted agent_transport = unix` under `mode = "auto"` | the node row is a single-host row (or was relabelled) in a multi-host fleet | re-enroll the node with a unicast TCP advertisement; `auto` never dials a socket on multi-host |
| `NODE_IDENTITY_REVOKED: … re-enrollment … required` | the node's current client or server serial is denylisted, or the agent presented a denylisted node-server leaf at connect/reuse | re-enroll with a fresh one-time bootstrap token (§5); the old denylist rows stay |
| `NODE_CREDENTIAL_MISSING: … multi-host dispatch refuses the legacy shared token` | node has no active per-node credential in a multi-host fleet | re-enroll or rotate the node to issue one; verify the control plane has the credential repository and migration `0100` applied |
| `NODE_CREDENTIAL_REVOKED: …` | the node's per-node credential was revoked and no active epoch exists | re-enroll the node with a fresh bootstrap token or rotate an authorized healthy lineage; do not expect fallback to `agent_auth_token` |
| `NODE_CREDENTIAL_INVALID: …` / agent `UNAUTHENTICATED: invalid per-node agent credential` | active credential row is bound to another node/audience, malformed, or presented metadata does not match the agent's persisted credential | inspect `node_agent_credentials` metadata and the agent's `node-credential.json` binding/path; re-enroll/rotate rather than editing the DB or copying files between nodes; confirm `credential_encryption` key resolution is consistent |
| `cannot resolve the per-node agent credential … fail-closed` / internal `cannot decrypt node agent credential` | encryption key is missing, changed/rotated, or ciphertext is tampered; dispatch fails closed and never falls back to `agent_auth_token` for a node with credential history | restore the matching `/etc/chv/encryption.key` with the database, or install a usable key and rotate/re-enroll each affected node to reissue its credential under the active key (`agent-auth-and-secret-rotation.md` §6) |
| agent: `deployment.topology = multi-host requires the per-node agent credential` | multi-host agent identity generation lacks `node-credential.json` (pre-#1054 or deleted/partial generation) | re-enroll the node (§5) to obtain a credential; do not enable the dev insecure bypass in production |
| agent: `node credential must have mode 0600` / `bound to node …` / symlink or path-escape error | credential file permissions/owner changed, a symlinked path component or credential file was introduced, the file is missing at the recorded path, or a file from another node/generation was copied in | restore a regular mode-0600 file owned by the agent user inside the live `identity/<generation>/` directory (do not follow symlinks) or re-enroll/rotate; a missing recorded credential never downgrades to legacy, and never copy credential files between nodes |
| `agent_transport.tls: …` at control-plane startup | dispatch identity material is unreadable, the key does not match the certificate, the client subject CN is not `chv-controlplane-client` (a DNS SAN alone is not accepted), EKU is not `clientAuth`, or the node CA is not a CA | fix `[agent_transport.tls].client_cert_path`/`client_key_path`/`ca_cert_path`; startup refuses until all three validate |
| agent: `… client_ca_path … is the node CA` | `[agent.grpc].client_ca_path` points at the enrolled node CA | point it at the dedicated control-plane client CA; trusting the node CA would let any node authenticate as the control plane |
| agent: `[agent.grpc].client_ca_path … not a valid PEM certificate` | the configured client CA is missing or unparseable | install the control-plane client CA (§2/§4); startup is fatal |
| `node <id> declares agent_transport = tcp but [agent_transport].mode = unix` | control plane is in `unix` mode | set `mode = "tcp"` or `"auto"` |
| `MIGRATION_TLS_UNSUPPORTED` before journaling | either node does not advertise `live-migration.memory-stream-tls` (for example explicit `legacy` authority or an older agent), or a request asks for something other than `TLS_REQUIRED` on `tcp:` | upgrade/enable Core-managed agents on both nodes; never expect a plaintext fallback. `unix:` migration is unaffected |
| `MIGRATION_TLS_MATERIAL_MISSING` before journaling | CP `[migration] ca_cert_path`/`ca_key_path` unset, or a node has no migration identity generation/material/report yet | configure the migration CA in `controlplane.toml` (restart CP) and re-enroll/rotate nodes so they receive migration identities; confirm known-present files |
| `MIGRATION_TLS_MATERIAL_INVALID` before journaling or at runtime config-validation stage | malformed/unreadable PEM, key/cert mismatch, wrong EKU/SAN, unsafe permissions/symlink, or confined `tls_dir` validation failure | restore the regular `0600` identity files in the live generation via rotation/re-enrollment; inspect agent migration TLS logs (role/stage/peer, no PEMs), never hand-edit generations or copy files between nodes |
| `MIGRATION_TLS_MATERIAL_EXPIRED` before journaling | migration leaf or CA expired/not yet valid beyond bounded skew or lacks the transfer validity horizon | rotate/re-enroll the node to issue fresh leaves; check host clocks; inspect `migration_tls` public metadata timestamps |
| `MIGRATION_TLS_TRUST_MISMATCH` before journaling | CA fingerprint mismatch, leaf does not chain to the CP migration CA, serial unissued/revoked, node identity mismatch, or server IP SAN differs from the validated `[migration] advertise_address` | re-enroll/rotate the node after confirming CP migration CA config matches and `[migration] advertise_address` is the intended unicast IPv4 inside `network_cidr`; check revocation history |
| `MIGRATION_TLS_HANDSHAKE_FAILED` at runtime | destination unreachable/rejected the TLS handshake after send invocation, with observed source-running proof; destination agents never emit this source-proof code | inspect both agents' migration TLS classification logs (migration_id/operation_id/role/stage/peer; no secrets) and destination identity/CA/clock state; source stays running/resumable with durable intent rollback, no plaintext retry or automatic source resume occurs; destination records park `NeedsAttention`/`MIGRATION_CUTOVER_UNKNOWN` |
| `MIGRATION_NETWORK_UNISOLATED` after configuring TLS | `[migration] network_cidr` unset or a node address absent/outside/duplicate/management address | set CP `[migration] network_cidr` and both agents' `[migration] advertise_address` inside that exclusive segment; TLS does not replace D-CL7 isolation |

## 8. Not covered here

- Fabric/VXLAN realization and per-node tap placement — ADR-021, E03.
- Shared storage and its export identity — ADR-031, E07.
- Live migration cutover and the full ADR-056 qualification matrix — ADR-033,
  E09, ADR-056. This runbook documents the credential/config surface only; see
  `docs/evidence/migration-memory-stream-tls-1246.md` for the explicit
  non-claims and remaining nested-KVM packet-capture gaps.
- Active-passive control-plane replication and manual fenced promotion — E14 /
  ADR-051 (design-only). Superseded HA-lite host fencing/VM takeover (E12) is
  not implemented.
- Certificate issuance automation for the two control-plane leaves; v1 is an
  operator-run script plus a restart.
