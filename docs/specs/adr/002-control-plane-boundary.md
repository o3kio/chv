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
gates; its P1 TCP/mTLS transport is implemented and lab-exercised, but remains
unqualified and unsupported. Until that qualification gate passes, single-host
is the only qualified and supported row below.

- **Single host (shipped):** gRPC over a local Unix-domain socket
  (`0600`) at the agent's configured `socket_path`.
  - Every control-plane → agent RPC carries the control plane's agent bearer
    token in the `x-chv-agent-token` gRPC metadata key. The agent compares it
    in constant time before any handler runs and rejects missing, wrong, or
    unconfigured tokens with `UNAUTHENTICATED` (fail-closed). One control
    plane sends the same token to every agent it serves, so those agents must
    share that control plane's token; per-node token selection is future
    ADR-029 work and does not provide per-node containment today.
  - The agent additionally verifies the peer UID of each accepted Unix
    connection via `SO_PEERCRED`. An empty
    `[security] agent_auth_allowed_peer_uids` means "the agent's own
    effective UID", which is the normal control-plane/agent service-user
    pairing on one host.
  - `[security] allow_insecure_agent_auth = true` is an explicit local-dev
    bypass. It is refused when `security.production = true` (the default) and
    requires a `dev`-feature agent build.
- **Multi-host (code-supported, unqualified; ADR-029):** gRPC over mTLS with
  certificate-based steady-state trust. E01 (#863) implemented this transport
  and exercised it on nested-KVM labs; it is not qualified or supported.
- Bootstrap token for initial enrollment.
- Certificate-based steady-state trust after enrollment.

### Secret separation (#662)

The single shared `jwt_secret` is no longer a credential for every purpose.
It remains the legacy migration master; the following keys are independently
configurable under `[secrets]`:

| Key | Purpose | Notes |
|-----|---------|-------|
| `user_jwt` | End-user session JWTs (BFF login) | Rejected for console/agent use |
| `console_jwt` | Short-lived serial-console JWTs | Must match on control plane and agent; tokens carry `aud = "chv:console"` |
| `agent_auth_token` | Control-plane → agent bearer token | One shared value: every agent served by a control plane must use that control plane's token. Per-node tokens are future ADR-029 work |
| `credential_encryption` | Backup S3 / NetBox credential encryption at rest | Explicit key; takes precedence over the key file and environment |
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
- every control-plane → agent RPC carries the control plane's agent bearer
  token (shared by all agents that control plane serves); the agent rejects
  unauthenticated requests before running a handler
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
