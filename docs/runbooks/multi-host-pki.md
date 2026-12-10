# Multi-host PKI and agent transport (cluster-1.0 / E01)

This runbook covers the credential set and configuration for a
`deployment.topology = multi-host` control plane that dispatches to node agents
over mTLS TCP instead of the single-host Unix socket.

It is the operational counterpart to
[ADR-029](../../specs/adr/029-multi-host-dispatch.md). It does not describe the
fabric (ADR-021 / E03), shared storage (ADR-031 / E07), or live migration
(ADR-033 / E09).

**No capability claim.** These credentials make multi-host dispatch work; they
do not qualify the cluster. Qualification is E13.

## 1. Trust model

Three independent CAs. They are never interchangeable, and the control plane
refuses to start if the separation is violated.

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
```

| Direction | Verified by | Trust anchor | Certificate | Required properties |
|---|---|---|---|---|
| Agent → control plane (server) | the agent | `[agent].control_plane_ca_cert_path` | `cp-server.crt` | `serverAuth` EKU, SAN covers the dialled name/address |
| Agent → control plane (client) | the control plane | `[tls].client_ca_path` | enrolled node-client cert, or the one-time bootstrap certificate | chains to the node CA, `clientAuth`, `CN`/first DNS SAN = node id |
| Control plane → agent | the control plane | `[agent_transport.tls].ca_cert_path` | node `serverAuth` cert | chains to the node CA, `serverAuth`, `CN`/first DNS SAN = node id |
| Control plane → agent listener | the agent | `[agent.grpc].client_ca_path` | `cp-client.crt` | `clientAuth`, `CN` = `allowed_client_identity` |

`[tls].client_ca_path` is the **node CA**, not the CP client CA: it verifies
the certificates nodes present *to* the control plane. The control plane's own
client identity (`cp-client.crt`) is used outbound and is unrelated to that
field.


Why the node CA must not sign the control-plane server certificate: every node
holds a node CA–signed certificate. If that same CA signed the control-plane
server certificate, any node could mint itself a valid control-plane identity.
The control plane checks this at startup (`multi-host control-plane TLS:`
prefix) and the agent checks it after enrollment.

## 2. Generate the credential set

```bash
scripts/gen-multi-host-pki.sh /etc/chv/pki 192.168.122.1 chv-cp.lab
```

Arguments: output directory, the **address agents dial**, optional DNS name.
The script:

- creates `node-ca`, `cp-server-ca`, `cp-client-ca` (4096-bit, 10 years by
  default), and the two control-plane leaves (27 months by default);
- puts the dialled IP (and optional DNS name) in the `cp-server` SAN;
- proves the three CAs are distinct and that neither control-plane certificate
  verifies against the node CA;
- refuses to overwrite existing files without `--force`;
- prints the exact configuration snippets for §3 and §4.

It never issues node certificates: those are minted by the control plane at
enrollment and delivered in the enrollment response. Node private keys stay on
the node.

### File placement

| File | Control plane | Agent | Rationale |
|---|---|---|---|
| `node-ca.crt` | yes (`[tls].ca_cert_path`, `[tls].client_ca_path`, `[agent_transport.tls].ca_cert_path`) | no | public; the CP issues with it and verifies agents against it |
| `node-ca.key` | yes (`[tls].ca_key_path`) | **never** | issuer key |
| `cp-server-ca.crt` | no | yes (`[agent].control_plane_ca_cert_path`) | agent's trust anchor for the CP |
| `cp-server.crt` / `cp-server.key` | yes (`[tls].server_*`) | no | the CP's own identity |
| `cp-client-ca.crt` | no | yes (`[agent.grpc].client_ca_path`) | agent verifies the CP client identity |
| `cp-client.crt` / `cp-client.key` | yes (`[agent_transport.tls].client_*`) | no | the CP's dispatch identity |
| node-client / node-server | cache only | cache only | issued at enrollment |
| `bootstrap-<node-id>.crt` / `.key` | no | one node only, until enrolled | enrollment bootstrap credential (§3) |

Permissions: directory `0750`, private keys `0600`, certificates `0644`.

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

For a **fresh** node this pair is what makes token-only enrollment work as
shipped. The control plane returns the long-lived node-client/node-server
identities in the enrollment response and the agent prefers them; delete the
bootstrap pair once `enroll-node` has succeeded. A node that already has a
valid enrolled identity does not need one.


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

The installer (`scripts/install.sh`) generates a **single-host** certificate set
(`DNS:localhost`, one CA for everything). It cannot be reused for multi-host;
the startup gate above rejects it by design.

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
```

The agent refuses to start when:

| Condition | Why |
|---|---|
| `control_plane_ca_cert_path` missing | the control-plane server certificate could not be verified (ADR-029 §3) |
| `security.allow_insecure_agent_auth = true` | the bypass is single-host development only |
| `CHV_ALLOW_INSECURE=1` (any build) | the peer-identity bypass is refused in multi-host |
| the configured control-plane CA is the enrolled node CA | a node cert holder could impersonate the CP |
| the listener cannot resolve a node-server identity | it must never fall back to a Unix-only posture |
| `allowed_client_identity` equals this node's own id | a node must not authenticate as the control plane |
| a TCP bind is a wildcard without `allow_wildcard_bind` | accidental exposure (ADR-029 §2.2) |

The agent-server certificate used by the listener is the **enrolled node-server
identity** (`agent-server.crt` in the cache) unless `[agent.grpc].cert_path` /
`key_path` are set explicitly. Rotation replaces the cached identity and the
listener adopts it **in the same rotation tick, in-process**: the rotated files
are written durably and parsed first, then the live TCP loop swaps to the new
`TcpListenerConfig` on the already-bound socket. There is no rebind and no agent
restart; if the rotated files cannot be parsed, the agent logs an error and keeps
serving the previous identity. An explicitly configured pair is never
overwritten (the operator owns it).

## 5. Enrollment sequence

1. Start the control plane with §3 and an empty database.
2. Mint a one-time bootstrap token and place it on the node as
   `/etc/chv/bootstrap.token` (owner `root:chv`, mode `0640`). The token is
   stored as a SHA-256 hash in `bootstrap_tokens`; see
   [`docs/DEPLOYMENT.md`](../../DEPLOYMENT.md) §10 for the exact insert.
3. Mint that node's enrollment bootstrap credential (§2) and place the pair on
   the node. This is the client certificate the first connection presents; the
   token is what authorises it.
4. Start the agent with §4. It dials `control_plane_addr` (override the
   default `https://127.0.0.1:8443` for a remote CP), verifies the CP server
   certificate against `control_plane_ca_cert_path`, enrolls, and receives the
   node-client and node-server identities. Delete the bootstrap pair afterwards.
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
| node-client / node-server | automatic, every 12 h (`rotate_certificate_serials` CAS + denylist) | none; a successful rotation advances `agent_endpoint_generation`, rewrites both identities, and the live listener reloads in-process. A revoked serial is refused at the next rotation, so the listener keeps the old identity only until it expires |
| control-plane server certificate | manual | replace `server_cert_path`/`server_key_path`, restart; agents verify on reconnect |
| control-plane client identity | manual | replace `[agent_transport.tls].client_*`, restart; a node listener accepts the new CN-identical certificate without a config change |
| node CA | out of scope for v1 | re-enrollment |
| control-plane CAs | out of scope for v1 | re-enrollment |

Revoking a node's identities (`revoke_node_identities`) denylists both the
node-client and node-server serials in one transaction. The BFF default
(`chvctl node revoke-certificate <id>`, no `certificate_serial`) uses that dual
form; an explicit `certificate_serial` keeps single-serial semantics for
retiring a stale leaf. After a dual revocation:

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
- control-plane startup validates `[agent_transport.tls]`: all three files are
  read, the node CA must parse as a CA, and building the rustls client config
  proves the key matches the certificate. The client leaf's CN or DNS SAN must
  be exactly `chv-controlplane-client` and its EKU must include `clientAuth`;
  bad material stops startup instead of failing per dispatch;
- the agent refuses an `[agent.grpc].client_ca_path` whose first certificate
  DER equals the enrolled node CA (`cache.ca_path`, falling back to
  `[agent].ca_cert_path`), because trusting the node CA as the control-plane
  client CA would let any node certificate authenticate as the control plane;
- placement excludes the node entirely, and node list/detail reports
  `identity_revoked: true` with `schedulable: false`;
- automatic rotation fails, so the old listener identity is not renewed.

**Presented-leaf check, not serial-equality pinning.** The control plane does
not require the presented node-server serial to equal the recorded
`server_certificate_serial`; it requires the presented serial not to be
denylisted. A superseded but never-revoked leaf therefore remains usable until
it expires. This is why containment revokes **both** node identities (the BFF
default), and why a stale leaf must be retired explicitly with
`--certificate-serial`. Strict equality pinning is not claimed.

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
  validates the dispatch identity (CA shape, key/cert match, CN/SAN, EKU).
- `cargo test -p chv-agent agent_refuses_the_node_ca_as_client_ca_even_reencoded`
  (plus `agent_accepts_a_distinct_client_ca` and
  `agent_refuses_an_unparseable_client_ca_as_fatal`) — the agent refuses the
  node CA as `client_ca_path`, including a re-encoded PEM of the same DER.
- The BFF router tests live in the control-plane crate:
  `revoke_certificate_default_denylists_both_identities_and_audits_once`,
  `revoke_certificate_explicit_serial_keeps_the_other_identity_live`, and
  `node_list_flags_a_revoked_identity_as_unschedulable` pin the dual default,
  single-serial override, one audit event, idempotent retry, and
  `identity_revoked`/`schedulable: false`.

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
| `agent_transport.tls: …` at control-plane startup | dispatch identity material is unreadable, the key does not match the certificate, the client CN/SAN is not `chv-controlplane-client`, EKU is not `clientAuth`, or the node CA is not a CA | fix `[agent_transport.tls].client_cert_path`/`client_key_path`/`ca_cert_path`; startup refuses until all three validate |
| agent: `… client_ca_path … is the node CA` | `[agent.grpc].client_ca_path` points at the enrolled node CA | point it at the dedicated control-plane client CA; trusting the node CA would let any node authenticate as the control plane |
| agent: `[agent.grpc].client_ca_path … not a valid PEM certificate` | the configured client CA is missing or unparseable | install the control-plane client CA (§2/§4); startup is fatal |
| `node <id> declares agent_transport = tcp but [agent_transport].mode = unix` | control plane is in `unix` mode | set `mode = "tcp"` or `"auto"` |

## 8. Not covered here

- Fabric/VXLAN realization and per-node tap placement — ADR-021, E03.
- Shared storage and its export identity — ADR-031, E07.
- Live migration cutover — ADR-033, E09.
- Fencing and HA takeover — E12.
- Certificate issuance automation for the two control-plane leaves; v1 is an
  operator-run script plus a restart.
