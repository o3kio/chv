# ADR-002 — Control Plane to Node Boundary

## Status
Accepted

## Date
2026-04-13

## Context
The control plane must remain authoritative for long-lived desired state, while the node must preserve runtime state during outages and reboots. Cloud Hypervisor should not be remotely reachable.

## Decision
The control plane communicates only with `chv-agent`.

### External transport

The shipped single-host topology and the explicitly configured multi-host
topology use different transports. ADR-029 tracks the design and qualification
gates; its P1 TCP/mTLS transport is implemented and lab-exercised, and per-node
agent credentials (#1054) are implemented with unit/integration tests, but
multi-host remains unqualified and unsupported. Until that qualification gate
passes, single-host is the only qualified and supported row below.

- **Single host (shipped):** gRPC over a local Unix-domain socket
  (`0600`) at the agent's configured `socket_path`.
  - Since #1054 (ADR-029 §6.2), the control plane presents a per-node agent
    credential (`x-chv-node-credential-id` / `-secret` / `-node` /
    `-audience` / `-epoch`) minted at enrollment and rotated with the node
    certificate. It is bound to one node id and audience
    `chv:agent:<node_id>`; the agent compares it in constant time before any
    handler runs and rejects missing, stale, revoked, wrong-node,
    wrong-audience, or malformed credentials with `UNAUTHENTICATED`
    (fail-closed). A credential issued to node A is rejected by node B.
  - The legacy shared bearer token (`x-chv-agent-token`) remains only as a
    single-host compatibility path for nodes/agents without a per-node
    credential. An agent with a configured per-node credential never accepts
    the legacy header as a downgrade, and a node whose per-node credential
    was revoked never falls back to the shared token. The legacy token does
    not provide per-node containment; new multi-host paths never send it.
  - The agent additionally verifies the peer UID of each accepted Unix
    connection via `SO_PEERCRED`. An empty
    `[security] agent_auth_allowed_peer_uids` means "the agent's own
    effective UID", which is the normal control-plane/agent service-user
    pairing on one host.
  - `[security] allow_insecure_agent_auth = true` is an explicit local-dev
    bypass. It is refused when `security.production = true` (the default) and
    requires a `dev`-feature agent build.
- **Multi-host (code-supported, unqualified; ADR-029):** gRPC over mTLS with
  certificate-based steady-state trust plus a required per-node agent
  credential; the legacy shared token is never sent. Enrollment/dispatch fails
  closed without a valid credential. E01 (#863) implemented the transport and
  exercised it on nested-KVM labs; #1054 implemented per-node credentials and
  their rotation/revocation isolation tests; neither is qualified or supported.
- Bootstrap token for initial enrollment.
- Per-node agent credential plus certificate-based steady-state trust after
  enrollment.

### Secret separation (#662)

The single shared `jwt_secret` is no longer a credential for every purpose.
It remains the legacy migration master; the following keys are independently
configurable under `[secrets]`:

| Key | Purpose | Notes |
|-----|---------|-------|
| `user_jwt` | End-user session JWTs (BFF login) | Rejected for console/agent use |
| `console_jwt` | Legacy short-lived serial-console/boot-log HS256 JWTs | Single-host/loopback compatibility only when no hardened key is configured; must match on control plane and agent; tokens carry `aud = "chv:console"`/`"chv:console-log"`. Managed relay uses a CP-only Ed25519 keypair: CP `console_ticket_signing_key_path`, agent-only public `console_ticket_verify_key_path` (ADR-029 §6.1/I9) |
| `agent_auth_token` | Legacy control-plane → agent shared bearer token | Single-host compatibility fallback only for nodes/agents without a per-node credential (#1054). One shared value: every such agent served by a control plane must use that control plane's token. New/multi-host paths use per-node credentials minted at enrollment and stored encrypted via the credential-encryption key; a revoked/rotated node credential never falls back to this token |
| `credential_encryption` | Backup S3 / NetBox secrets and per-node agent credentials encryption at rest | Explicit key; takes precedence over the key file and environment |
| `credential_encryption_file` | Path to a 0600 64-hex key file | Takes precedence over `CHV_ENCRYPTION_KEY_FILE` / `CHV_ENCRYPTION_KEY`; never derived from `jwt_secret` (#336) |

When a key is absent, it is derived from the legacy `jwt_secret` with
HMAC-SHA256 domain separation and a versioned label. This keeps an existing
single-host install operational without new configuration, but the first
upgrade invalidates existing user sessions and in-flight console URLs once,
and the derived keys rotate together with the master. Explicit values are
required for independent rotation. Validation is fail-closed: explicit values
must be at least 32 characters, must not be the development placeholder, and
must not duplicate another purpose. Rotation and migration are documented in
[`../../runbooks/agent-auth-and-secret-rotation.md`](../../runbooks/agent-auth-and-secret-rotation.md).

### Local VMM boundary
- only `chv-agent` may call Cloud Hypervisor
- Cloud Hypervisor is accessed only over local Unix API sockets
- Cloud Hypervisor APIs must never be exposed remotely

### Desired state authority
- control plane owns long-lived desired state
- node reports observed state
- node may preserve local runtime state during partition
- node must not invent new long-lived desired state independently

## Consequences
Pros:
- single trusted entrypoint on the node
- easier auditing and authorization
- clean operational and security boundary

Cons:
- `chv-agent` becomes operationally critical
- the local durable cache must be implemented carefully

## Rules
- all remote mutations flow through `chv-agent`
- every control-plane → agent RPC carries a per-node agent credential bound to
  that node id/audience (or, only on the single-host compatibility path for
  nodes with no credential, the legacy shared bearer token); the agent rejects
  unauthenticated requests before running a handler. Multi-host dispatch
  requires and sends only the per-node credential and fails closed without one;
  rotation/revocation of one node's credential does not affect another node
- the single-host agent listener is a Unix-domain socket, `0600`, and gated
  by peer UID; the explicitly configured multi-host listener is TCP with
  mTLS and certificate identity (code-supported and lab-exercised, but
  unqualified and unsupported — ADR-029)
- user, console, agent, and credential-encryption keys are distinct and may
  not be reused for another purpose
- desired-state generations are monotonic decimal strings
- the control plane reserves generations from a durable sequence inside the
  operation-INSERT transaction for every accepted mutation of an existing
  resource (control-plane accept, BFF VM/volume/network mutation handlers, and
  the VM-delete detach completion); concurrent mutation acceptances therefore
  never share a number. Initial resource creation is outside the sequence: the
  create handlers write generation `1` for a newly generated resource id,
  which is safe because generations are scoped per resource and later
  mutations reserve above the durable floor
- stale desired-state generations must be rejected cleanly
- non-numeric generation values must be rejected as invalid contract input
- retries should be safe and idempotent where possible

## Related ADRs
- **ADR-007** references the compatibility matrix and rollback policy during upgrades. Desired-state generation strings (defined in this ADR) remain authoritative during version skew; rollback targets must validate generation compatibility.
