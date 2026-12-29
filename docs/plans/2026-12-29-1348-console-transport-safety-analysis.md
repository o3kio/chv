# Issue #1348 — Serial Console and Boot-Log Transport Safety Analysis

**Date:** 2026-12-29
**Status:** Analysis and recommendation (docs-only; no implementation)
**Issue:** [#1348](https://github.com/o3kio/chv/issues/1348)
**Lane:** Wave 10 L3
**Related:** [ADR-029](../specs/adr/029-multi-host-dispatch.md),
[ADR-044](../specs/adr/044-webui-architecture-boundary.md),
[ADR-057](../specs/adr/057-graphical-console-proxy.md),
[DEPLOYMENT.md](../DEPLOYMENT.md#multi-node-websocket-console-routing)

## Maintainer Constraint

The maintainer direction for #1348 is:

> between the node communication we need to be carefull not to expose new
> ports, make an analyse if we can use the loopback for the console and divert
> the traffic with chv-agent to the controller. safety is our first concern

This note evaluates the current node, agent, control-plane, BFF, and nginx
console paths against that constraint. It recommends a transport that keeps
the agent's browser-facing console listener on loopback and does not add a new
node port.

## Executive Recommendation

**Do not expose node port `8444` to the management network or any other
network for remote console access.**

Use the **existing control-plane → agent mTLS gRPC listener** (`[agent.grpc]`,
default port `9443` on multi-host nodes and the existing Unix socket on
single-host) as the node transport for serial console and boot-log reads:

1. Keep `console_bind = "127.0.0.1:8444"` as the node and all-in-one default
   for safety and local compatibility. If an explicit `--console-bind` option is
   added later, its default **must remain `127.0.0.1:8444`**; non-loopback
   binding must require explicit operator opt-in, TLS, and a firewall warning,
   and is not the recommended remote-console path.
2. Add a node-local agent streaming/read API on the **existing** agent gRPC
   server: an attach-console bidirectional stream and a bounded boot-log tail
   read. The RPCs ride the existing mTLS listener/service surface; they do not
   open a new TCP port or a new listener.
3. Terminate the browser WebSocket at the **control-plane/BFF HTTP surface**
   (already behind the nginx `:443` edge on `127.0.0.1:8080`, no new port) and
   bridge it over the existing `NodeClientPool` mTLS dispatch channel to the
   owning node. The browser continues to talk only to the edge; the BFF
   continues to own user authentication, VM ownership authorization, and audit.
4. Route `POST /v1/vms/console` (boot-log) through the same agent read RPC
   instead of reading `state.agent_runtime_dir` on the control-plane host. The
   current boot-log handler only works when the log file exists locally, so a
   remote multi-host control plane otherwise returns an empty or misleading
   log.
5. Treat `chv-console-backends.conf`, `agent_ws_address`, and nginx directly
   proxying `/ws/vms/{node_id}/...` to `node:8444` as **legacy/direct mode**,
   not the default remote path. Do not automatically add `:8444` map entries or
   rebind the agent console to make remote consoles "just work".

This recommendation preserves the control-plane boundary in ADR-002/ADR-044
and satisfies the "no new ports" constraint. It does require an explicit
amendment to ADR-029 §6.1, which currently says "Console is not multiplexed
onto the gRPC listener", and to the §2 listener-exposure table; see
[Decision Required](#decision-required-adr-amendment).

## Current State and Evidence

### Node configuration and listeners

- `scripts/install.sh` `render_agent_multihost_config` writes
  `console_bind = "127.0.0.1:8444"` for the node role and configures
  `[agent.grpc]` with `bind`, `advertise_addr`, `port = 9443`,
  `client_ca_path = cp-client-ca.crt`, and
  `allowed_client_identity = "chv-controlplane-client"`. The all-in-one
  template and `scripts/quick-install.sh` also write loopback `console_bind`.
- `crates/chv-config/src/lib.rs` defines `default_console_bind()` as
  `127.0.0.1:8444`.
- `cmd/chv-agent/src/main.rs` binds `ConsoleServer::try_bind(&config.console_bind)`
  unconditionally at startup and separately binds the optional TCP agent gRPC
  listener from `[agent.grpc]` with TLS and hot certificate reload
  (`serve_tcp_with_reload` plus `serve_unix`). On single-host the gRPC surface
  is the Unix socket; on multi-host the mTLS `:9443` listener is the dispatch
  transport.
- There is no TLS implementation in the agent console HTTP/WebSocket server
  today. A non-loopback `console_bind` would therefore be plaintext WebSocket
  unless an external proxy terminates TLS.

### Agent console server

`crates/chv-agent-core/src/console_server.rs` implements the legacy/local
console listener:

- Route: `GET /vms/:vm_id/console` (browser proxied path is rewritten by nginx
  to this route).
- Authentication: HS256 JWT with audience `chv:console`, mandatory `sub`,
  `aud`, and `exp`; ticket must arrive in `Sec-WebSocket-Protocol`, never in
  the URL query string. `sub` must equal the path `vm_id`.
- Ticket claims today are `{sub, username, aud, exp}`: 60-second TTL, no
  `jti`, no `node_id` claim, and no per-node audience. BFF and agents share the
  `[secrets].console_jwt` HMAC key.
- Limits: per-VM rate limit of one connection per 2 seconds; consumed-token
  cache is an LRU of 2048 entries with a 5-minute cleanup (blind capacity
  eviction is possible under pressure); 64 KiB max frame/message; 300-second
  read/write idle timeout; scrollback replay in 32 KiB chunks; live view is
  intentionally lossy on lag and recovers by reconnect + scrollback.
- The listener binds whatever `console_bind` says, including non-loopback.
  It does not itself listen only on loopback; loopback safety comes from the
  default and installer configuration.

### BFF and nginx paths

- `crates/chv-webui-bff/src/handlers/vms.rs` `get_vm_console_url` requires a
  valid session token and `require_vm_owner`, looks up `node_id` from
  `live_vms`, rejects removed/tombstoned nodes, and mints the 60-second
  `chv:console` ticket. If `nodes.agent_ws_address` is non-empty and
  `?proxied=true` is not set, it returns a direct
  `ws(s)://{agent_ws_address}/vms/{vm_id}/console`. If the column is present
  but empty, or `?proxied=true` is set, it returns the relative path
  `/ws/vms/{node_id}/{vm_id}/console`. If the column is `NULL`, it fails
  closed with HTTP 503 `CONSOLE_ROUTE_UNAVAILABLE` (`node ... has no routable
  agent address`).
- `scripts/install.sh` and the example nginx configurations implement the
  relative path by rewriting `/ws/vms/{node_id}/...` to
  `/vms/{vm_id}/console` and forwarding to the `$ws_backend` map. The map's
  default is `127.0.0.1:8444`; multi-node entries are operator-supplied
  `IP:port` literals pointing at each node's agent console port. This means
  remote proxied mode currently requires exposing `:8444` on each node to the
  nginx/control-plane host.
- On a control-plane-only host no local agent listens on `127.0.0.1:8444`, so
  the branch's nginx map default is inert until an operator adds per-node
  entries. That avoids an accidental listener on the CP but does not solve
  remote console access without exposing `:8444`.
- `get_vm_console` (boot-log endpoint `POST /v1/vms/console`) enforces
  `require_vm_owner` and reads
  `state.agent_runtime_dir/vms/{vm_id}/console.log` directly from the local
  control-plane filesystem, tailing up to 256 KiB and 500 lines. That is a
  local-file shortcut that does not cross the control-plane boundary to the
  owning node.

### Existing control-plane ↔ agent mTLS channel

- ADR-029 already ratifies mandatory mTLS on the agent TCP gRPC surface with a
  dedicated control-plane client CA, split `node-server`/`node-client`
  identities, `node-server` certificate serial checking/revocation, and
  per-node dispatch credentials (`#1054`) bound to node id and audience.
- `crates/chv-controlplane-service/src/node_endpoint.rs`
  (`resolve_node_endpoint`) resolves the node endpoint (`Unix` or `Tcp { host,
  port, server_name }`) from the persisted advertisement and
  `[agent_transport]` posture, and returns its endpoint generation.
- `crates/chv-controlplane-service/src/node_client_pool.rs`
  (`NodeClientPool`) pools channels keyed by `(node_id,
  endpoint_generation)` and re-checks certificate and credential validity on
  reuse.
- `crates/chv-controlplane-service/src/node_client.rs` (`NodeClient`) builds
  the client/channel, attaches the active per-node credential metadata,
  verifies the presented `node-server` certificate serial during the TLS
  handshake, and maps failures to typed backend errors.
- `crates/chv-agent-core/src/agent_server.rs` authenticates every gRPC request
  through peer identity (control-plane client CA/identity on TCP, Unix peer
  credentials on UDS) and the per-node credential/legacy-token interceptor.
- `proto/controlplane/control-plane-node.proto` serves `LifecycleService`,
  `ReconcileService`, `ImageService`, etc. on that same agent gRPC server.
  The agent's outbound `ControlPlaneClient` in
  `crates/chv-agent-core/src/control_plane.rs` is a separate direction used
  for enrollment, reports, acks, monitoring, and volume leases.

## Options Evaluated

| Option | New node port? | Browser surface | AuthN/AuthZ | Security/operational assessment |
|---|---|---|---|---|
| A. Expose agent `:8444` directly or via existing nginx `$ws_backend` map | **Yes** (8444 opened to CP/management/browser) | nginx → node `:8444` | Short-lived JWT only; shared HS256 secret; no TLS in agent listener | **Rejected for remote default.** Violates the maintainer constraint, adds a plaintext HTTP/WS listener on a node management address, relies on firewall and operator discipline, and lacks per-node ticket signing. Keep as legacy opt-in only. |
| B. **Recommended:** BFF WebSocket bridge → existing node mTLS gRPC (`:9443` / Unix socket) → agent console/log RPC | **No** (reuses existing `[agent.grpc]` listener/UDS and BFF HTTP listener) | nginx → BFF `127.0.0.1:8080` → existing node mTLS channel | BFF session + `require_vm_owner`; node-scoped single-use ticket validated again by agent; mTLS client identity + per-node credential | **Recommended.** No new port, no plaintext node listener, centralized edge/authz/audit, reuses existing dispatch pool, endpoint resolver, revocation, and credential rotation. Requires ADR-029 §6.1 amendment and a BFF WebSocket/gRPC bridge. |
| C. Agent-initiated outbound reverse tunnel/stream over existing agent → CP gRPC (`:8443`) | **No** | nginx → BFF → CP broker → outbound agent stream | Same as B, plus broker/session-key authentication | **Not first slice.** Adds a broker, long-lived stream lifecycle, reconnect/resume, backpressure, and multiplexing of user data over the telemetry/reconcile connection. Since CP → agent `:9443` is already required for lifecycle dispatch, it does not reduce current port exposure. Revisit only if the product moves to a one-way "CP never dials nodes" topology or removes inbound `:9443`. |
| D. Operator SSH tunnel / external TCP proxy to `:8444` | Usually yes | Out-of-band | Operator-managed | **Not a product design.** Unsupported, unauditable, easy to misconfigure, and still exposes the plaintext listener to a proxy. |

### Why option B fits the safety constraint

- `:9443` is already a required, mTLS-protected multi-host agent listener; the
  change adds RPC methods to an existing authenticated listener rather than
  opening a port. Single-host keeps using the existing Unix socket, so no new
  listener appears there either.
- The browser-facing surface remains the TLS edge. The BFF is already the
  authorization point for `console-url`, boot-log, and VM ownership; keeping
  the WebSocket bridge there removes the current split where nginx routes to a
  node listener that only trusts a shared-secret ticket.
- The agent's `console_bind` remains loopback. It can continue to serve local
  tooling/single-host compatibility, and can later be disabled or left as a
  local-only fallback without changing the remote transport.
- The same transport can later carry the graphical console stream from
  ADR-057 without introducing another node port, provided the anti-SSRF and
  token rules in that design are preserved.

## Security Design Requirements for the Recommended Transport

These are requirements for implementation slices, not claims about the current
tree.

### Authentication and authorization

1. **User authorization stays in BFF/CP.** Keep session authentication and
   `require_vm_owner` on the console URL, boot-log, and WebSocket bridge entry
   points. Derive `node_id` from the database's `live_vms` row for the requested
   `vm_id`; do not trust a browser-supplied `node_id` path segment to select an
   arbitrary node. Reject a mismatched path `node_id` with a typed error, and
   apply the same VM-owner check to boot-log.
2. **Node session authentication is defense in depth.** Keep a short-lived
   console ticket (`aud = "chv:console"`, or a distinct node-scoped console
   audience) minted by BFF and validated by the agent on the gRPC attach call.
   The agent must not treat "the CP mTLS channel is open" as permission to
   attach to any VM; it must validate ticket signature, expiry, audience,
   `sub == vm_id`, and node binding.
3. **Close the shared-console-key gap before enabling remote relay.** The
   current fleet-wide HS256 `console_jwt` means any node holding the key can
   mint a ticket accepted by another node. Add a `jti`, a node binding
   (`node_id` claim or `node:<node_id>` audience), and per-node/asymmetric
   signing (or a CP-only signing key with node public verification). This
   hardening is Slice 1 below and MUST land before the BFF remote relay
   (Slice 3) is enabled by default or advertised as production-ready; the new
   BFF route remains disabled/gated until it merges, and legacy direct mode
   stays explicit opt-in. At minimum, never regress the existing audience
   separation from session JWTs.
4. **Per-node credential and mTLS remain enforced.** Console/log RPCs must use
   the existing `DispatchAuth` per-node credential metadata and node-server
   certificate serial checks; a revoked certificate or rotated/revoked node
   credential must stop console and log access with the same fail-closed
   behavior as lifecycle dispatch.
5. **No ticket leakage.** Continue passing the ticket only in
   `Sec-WebSocket-Protocol` for the browser handshake; never in URL query
   strings, logs, or error messages. The gRPC stream carries the ticket in
   request metadata/message fields over mTLS, not in metric labels or logs.
6. **Audit.** Record console issuance/attach termination (actor, vm_id,
   node_id, ticket/session id, result) in the existing audit mechanism, and
   ensure boot-log reads are covered by the same read authorization and
   structured logging without dumping console content.

### Replay, limits, and resource safety

- Reuse the existing per-VM connection rate limit (one attach per 2 seconds)
  and add bounded concurrency caps (for example one active interactive console
  per VM, plus explicit per-node and per-user stream caps). Reject excess
  streams with typed errors rather than queueing unbounded work.
- Use an expiry-aware **fail-closed** consumed-ticket set keyed by `jti` (or
  the full ticket) retained until `exp`; do not allow blind LRU eviction of
  unexpired tickets under load. The current 2048-entry LRU is acceptable for a
  loopback listener but is a weak replay bound once tickets cross hosts.
- Preserve frame limits (64 KiB), resize validation (1..=1000 dimensions),
  300-second idle close, bounded scrollback replay, and lossy-lag semantics
  from `console_server.rs`. Enforce backpressure at the gRPC stream and BFF
  WebSocket relay; never buffer unbounded PTY output in the CP or agent.
- Revalidate VM state/PTY availability at attach time on the agent. Close the
  stream cleanly when the VM stops/deletes or the agent drains consoles during
  shutdown, matching the existing drain-and-close discipline.
- Boot-log RPC accepts only `vm_id` (and bounded tail/cursor options), never a
  filesystem path. The agent resolves the path under its configured runtime
  directory, validates `vm_id` with the shared id validator, rejects path
  escape/symlink surprises, and enforces a hard response cap (for example
  256 KiB / 500 lines) plus clear truncation metadata. Preserve empty-log
  behavior (`NotFound` → empty content) and map permission/IO errors to typed
  errors without exposing host paths.

### Firewall and exposure

- **No new node port.** Node firewall rules continue to expose only the
  existing required management listener(s): agent mTLS gRPC `9443/tcp` (restrict
  to the control-plane host or trusted management network) and any existing
  fabric/migration ports. Do not open `8444` remotely.
- The control plane's BFF/WebSocket listener stays on `127.0.0.1:8080` behind
  nginx or the binary TLS edge; nginx remains the only browser-facing surface.
- `console_bind` stays `127.0.0.1:8444` by default. Any future installer
  `--console-bind` flag must default to loopback, require explicit opt-in for
  a non-loopback address, and (because the agent listener is plaintext today)
  should be refused for non-loopback addresses until agent-side TLS is
  implemented. Document direct mode as legacy/discouraged, not a recommended
  workaround.
- Update inventory/capability reporting so an upgraded CP only attempts the
  gRPC console/log path against nodes that advertise support. An old node
  must produce a typed `CONSOLE_ROUTE_UNAVAILABLE`/capability refusal, not a
  fallback that silently opens or dials `:8444`.

## Rollout and Legacy Compatibility

1. **Single-host / all-in-one:** Browser → nginx → BFF WebSocket route on the
   existing HTTP listener → existing local agent gRPC Unix socket → PTY/log.
   `console_bind = 127.0.0.1:8444` remains for compatibility; no new TCP
   listener is needed. Existing `/ws/vms/...` URLs keep working because nginx
   forwards them to BFF instead of the `$ws_backend` map.
2. **Multi-host:** Browser → control-plane nginx → BFF → `NodeClientPool`
   endpoint resolver → existing agent mTLS `:9443` `ConsoleService` → PTY/log.
   No per-node nginx map entries and no `:8444` firewall openings are needed.
3. **Rolling upgrade:** Land ticket hardening (Slice 1), then the agent RPC
   and capability advertisement (Slice 2), then the BFF bridge behind its
   default-off gate and the nginx route (Slices 3–4). During the window where
   BFF has the bridge but a node is old, return a clear typed unavailable
   response and keep the documented manual/local path; do not auto-expose
   `:8444`. When the installer updates a managed nginx site, preserve operator
   files but stop relying on `chv-console-backends.conf`; document that legacy
   map entries are ignored/deprecated and should be removed after all nodes
   are upgraded.
4. **Legacy direct mode (`agent_ws_address`):** Keep parsing the column for
   backward compatibility, but after ticket hardening and the gated BFF relay
   are enabled, default new multi-host installs to the proxied BFF path and
   never populate `agent_ws_address` automatically with a non-loopback `:8444`
   endpoint. Direct mode remains an explicit operator choice with the existing
   firewall/TLS warnings.
5. **Boot-log compatibility:** Keep the `POST /v1/vms/console` response shape
   (`{vm_id, content, lines}`), add truncation/cap metadata only additively if
   needed, and keep CLI/UI polling behavior unchanged. Remote nodes must use
   the agent read RPC; single-host may use the same RPC via the Unix socket so
   there is one implementation and no filesystem-mode drift.

## Decision Required: ADR Amendment

ADR-029 §6.1 currently states:

> Console is not multiplexed onto the gRPC listener.

It also already requires the console token to be CP-signed, short-lived, and
audience-scoped to `node:<node_id>`, forbids the shared symmetric `jwt_secret`
as the cross-host trust root, and notes console token signing is still pending
P2. Those are existing requirements to preserve, not new proposals in this
note. ADR-029 §2's listener-exposure table separately states that on
multi-host the agent console binds the management address with TLS.

The recommended transport keeps the **browser-facing console listener** off
the gRPC listener (browser still connects to the edge/BFF WebSocket), but it
does carry the node-bound console stream and boot-log reads as RPCs on the
existing agent mTLS gRPC listener. That is a deliberate amendment, not an
accidental violation. A follow-up ADR-029 amendment (or new ADR) must record:

- the BFF-terminated WebSocket + agent gRPC stream boundary;
- amendment of the §2 listener-exposure table so the multi-host agent console
  row no longer requires binding the management address with TLS for remote
  access: default loopback `127.0.0.1:8444` with no automatic exposure, and
  direct non-loopback/TLS console bindings legacy opt-in only;
- amendment of §6.1's "Console is not multiplexed onto the gRPC listener"
  statement to allow node-bound console/log RPCs on the existing agent mTLS
  gRPC listener;
- the loopback-only `console_bind` default and explicit opt-in rule;
- preservation and implementation of the existing §6.1 CP-signed,
  short-lived, node-scoped ticket requirement (per-node audience/asymmetric
  signing) plus replay (`jti`) requirements;
- that existing direct `agent_ws_address`/nginx-map mode is legacy.

ADR-044's forbidden "Browser → chv-agent" path remains forbidden and is
strengthened by this design.

## Bounded Implementation Slices

Each slice is independently reviewable and preserves the default-safe posture
until the next slice lands.

### Slice 0 — Decision and contract (docs-only)

- Amend ADR-029 §2 listener-exposure table and §6.1 (or add an ADR) with the
  decision above, including the no-new-port constraint, loopback
  `console_bind` default, BFF bridge boundary, ticket hardening, and
  legacy-mode disposition.
- Update `docs/specs/ops/chvctl-cli-spec.md` wording if needed; note the BFF
  now owns `/ws/vms/...` rather than an external proxy for the managed path.
- Run `make docs-check` and `git diff --check`.

### Slice 1 — Console ticket hardening (prerequisite for remote relay)

- Add `jti`, node binding (`node_id` claim or `node:<node_id>` audience), and
  per-node/asymmetric signing (or a CP-only signing key with node public
  verification) to console tickets; move remote acceptance away from the
  fleet-wide HS256 `console_jwt` secret.
- Replace blind LRU ticket replay tracking with an expiry-aware, fail-closed
  consumed-ticket set keyed by `jti` retained until `exp`.
- Update BFF minting/validation and existing loopback agent console validation,
  with tests for expiry, audience, subject, cross-node rejection, replay under
  pressure, and key-rotation/verification failure. Do not enable the BFF
  remote relay by default in this slice.

### Slice 2 — Proto and agent RPC surface

- Must land after Slice 1 ticket hardening so the new RPCs validate the
  hardened claims and replay set rather than adding parallel legacy validation.
- Add additive proto RPCs to `proto/controlplane/control-plane-node.proto`
  (new `ConsoleService` or additive methods on the existing node API) for:
  - `AttachConsole`: bidirectional stream carrying initial attach request
    (`vm_id`, ticket, terminal size), raw console input/output frames, resize
    frames, and typed close/status;
  - `ReadBootLog`: unary bounded tail request/response (`vm_id`, cap/cursor
    options; content, line count, truncation metadata).
- Implement both in `chv-agent-core` on the existing `AgentServer` gRPC
  listener (UDS and mTLS TCP). Extract transport-neutral console session
  validation/PTY/broadcast/resize/idle/rate/replay logic from the axum handler
  so the WebSocket endpoint and gRPC stream share one security core.
- Agent-side validation: shared id validation, ticket validation (audience,
  expiry, subject, `jti`, node binding, hardened signature), fail-closed
  replay, rate/replay, VM/PTY availability, bounded log read with no path
  input, typed errors, and console drain on shutdown.
- Tests: ticket acceptance/rejection/expiry/audience/subject mismatch, replay
  (including capacity-pressure fail-closed), rate limit, frame/idle limits,
  VM stop/delete close, boot-log cap/truncation/missing log/path rejection,
  and UDS + mTLS parity.

### Slice 3 — BFF/control-plane bridge and boot-log routing

- Prerequisites: Slices 1 and 2. The new BFF route stays disabled/gated
  (configuration/capability check) until ticket hardening has landed and the
  node advertises the console/log RPC; never fall back to direct `:8444`.
- Define a narrow transport trait in `chv-webui-bff` (following the existing
  `MutationService` adapter pattern) for opening a console stream and reading a
  boot log; implement it in `chv-controlplane-service` over `NodeClientPool`
  with the existing endpoint resolver, per-node credential, certificate serial
  checks, circuit breaker, and timeouts. Wire it in
  `cmd/chv-controlplane/src/bootstrap.rs` without adding a `bff →
  controlplane-service` dependency cycle.
- Add a BFF WebSocket route on the existing HTTP listener for
  `/ws/vms/:node_id/:vm_id/console`: validate the subprotocol ticket, resolve
  and verify `node_id` from `live_vms` for `vm_id`, authorize ownership,
  enforce stream caps/limits, bridge WebSocket frames to the agent gRPC stream,
  and map agent/route failures to typed `CONSOLE_ROUTE_UNAVAILABLE`/auth
  errors.
- Change `get_vm_console_url` to return the same-origin BFF path by default
  for the managed path once the ticket-hardening gate above is satisfied; only
  use direct `agent_ws_address` when explicitly configured and documented as
  legacy. While the gate is off, retain the existing path selection.
- Change `get_vm_console` to call the agent boot-log read via the node client
  (Unix socket on single-host, mTLS TCP on multi-host) instead of reading the
  CP-local `agent_runtime_dir`; preserve owner check, tail size/line bounds,
  and response shape.
- Tests: BFF route authz/ownership/node-path mismatch, ticket forwarding,
  WebSocket↔gRPC frame bridge including resize/binary/close, node unreachable
  typed failure, boot-log remote path (no local file), single-host UDS parity.

### Slice 4 — Installer, nginx, exposure, and docs

- Update installer-managed nginx site and example configs so `/ws/vms/...`
  proxies to the BFF at `127.0.0.1:8080` over HTTP/WebSocket (still behind the
  TLS edge). Stop requiring per-node `$ws_backend` `IP:8444` entries on the
  managed path; keep the create-once drop-in preserved but mark it legacy and
  document removal. Ensure the site still rejects `/internal/` and preserves
  WebSocket headers/timeouts.
- Keep `console_bind = "127.0.0.1:8444"` in all installer/templates. If a
  `--console-bind` installer flag is introduced, default it to loopback and
  refuse/warn on non-loopback until agent TLS exists; do not add any automatic
  non-loopback binding.
- Capability advertisement/negotiation from the agent inventory; fail closed
  with typed unavailable on old agents rather than falling back to `:8444`.
- Update `docs/DEPLOYMENT.md`, `docs/DEPLOYMENT-ARCHITECTURE.md`,
  `docs/ARCHITECTURE.md`, `docs/OPERATIONS.md`,
  `docs/install/installer-reference.md`, package/quickstart port tables,
  `docs/examples/nginx/README.md`, `docs/examples/nginx/chv-ui.conf`, and
  `packaging/nginx/chv-example.conf` to state:
  - remote serial console and boot-log use the existing mTLS gRPC `:9443`
    (or UDS on single-host) through the BFF; **no new node port**;
  - `8444` remains loopback-default and must not be exposed; direct mode is
    legacy/discouraged and requires explicit operator action;
  - `:9443` is existing management mTLS only and must be restricted to the
    control-plane/management network;
  - browser traffic is still only edge TLS, ticket remains in
    `Sec-WebSocket-Protocol`, and boot-log now reads the owning node's log.
- Tests/checks: installer packaging tests updated for new nginx target and
  preserved legacy drop-in behavior, shell negative tests for any bind flag,
  `make docs-check`.

### Slice 5 — Audit, metrics, and qualification

- Add audit records for issuance/attach/close and boot-log reads; add metrics
  that exclude ticket/console content.
- Qualify single-host UDS bridge and multi-host mTLS bridge (including
  cross-node ticket rejection and replay evidence, revocation, credential
  rotation, old-agent refusal, VM stop/delete drain, reconnect/backpressure,
  and no-`:8444` firewall evidence) after Slices 1–4 before claiming
  multi-host console support. Keep the documented claim tier honest until
  that evidence exists.

## Explicit Answer on `--console-bind`

Yes: **an explicit opt-in `--console-bind` default must remain
`127.0.0.1:8444` for safety.** The recommended remote path never needs a
non-loopback console bind. Do not change installer defaults or add automatic
per-node `:8444` mappings. If the flag is added, non-loopback must be an
explicit operator decision with a startup warning and firewall/TLS
requirements; until the agent console listener supports TLS, non-loopback
binding should be refused or at minimum never presented as a supported safe
configuration.

## Documentation Statements Required After Implementation

The following claims must appear (and stay consistent) in operator and
architecture docs:

1. **No new node port:** remote serial console and boot-log ride the existing
   control-plane → agent mTLS gRPC transport (`[agent.grpc]`, default `:9443`)
   on multi-host and the existing Unix socket on single-host, bridged by the
   BFF behind the TLS edge.
2. **Loopback default:** `console_bind = "127.0.0.1:8444"` remains the default
   for all-in-one and node roles; direct `:8444` access is legacy/opt-in and
   must not be exposed to untrusted networks.
3. **Firewall:** only the existing management mTLS port (`:9443`) may be
   reachable from the control plane to nodes, restricted to the
   control-plane/management network; never open `8444` remotely for this
   feature.
4. **Auth/ticket:** user session + `require_vm_owner` authorize issuance;
   browser receives a short-lived, single-use, node-scoped console ticket via
   `Sec-WebSocket-Protocol` only; agent revalidates ticket and mTLS/credential
   identity; boot-log reads are owner-authorized and bounded.
5. **Boot-log:** `POST /v1/vms/console` reads the owning node's bounded
   `console.log` tail through the agent; it is no longer a CP-local filesystem
   read.
6. **Legacy mode:** `agent_ws_address` and `/etc/nginx/conf.d/chv-console-backends.conf`
   direct-to-agent mappings are legacy/direct mode, preserved only for
   explicit compatibility and not required or configured by default.
7. **Claim tier:** multi-host console/boot-log via the new bridge is
   code-supported/unqualified until Slice 5 qualification evidence exists;
   do not overclaim.
