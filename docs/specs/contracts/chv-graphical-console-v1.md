# CHV Graphical Console Contract v1
**Status:** Draft (`2026-12-28`) — Design only; not implemented or qualified
**Consumers:** `chv-webui-bff`, `chv-agent`, `chv-nwd`, `ui` (CLI / `chvctl` is future / out of v1 scope)
**Authority:** [ADR-057](../adr/057-graphical-console-proxy.md), [Graphical Console Component Spec](../component/graphical-console-spec.md)

## 1. Purpose and Scope

This contract defines the wire, token, transport, and address-resolution
boundaries for CHV's **Option 1** graphical console: an authenticated,
node-local WebSocket-to-TCP proxy connecting browser (`ui`) clients to
guest-side VNC or RDP servers without exposing guest network segments to the
operator edge.

In scope:

- BFF HTTP session-minting endpoint (`POST /v1/vms/{vm_id}/graphical-console-session`);
- short-lived, single-use graphical console JWT (`aud = "chv:gfx-console"`);
- `chv-agent` WebSocket binary framing, authentication transport, rate limiting,
  and port allowlisting;
- `chv-nwd` node-local guest IP address resolution contract;
- structured `chv-errors` codes, HTTP status mappings, and security/audit invariants.

Out of scope, and explicitly **not claimed** by v1:

- **CLI (`chvctl`) graphical console client** — future / out of v1 scope;
- **Option 2 (`vhost-user-gpu` / virtual GPU framebuffer capture)** — not part
  of this v1 contract;
- in-guest VNC/RDP server provisioning, guest OS credential management, or
  protocol-level VNC/RDP authentication proxying;
- UDP-based RDP transport or multi-session screen multiplexing.

## 2. Normative Terms

The key words **MUST**, **MUST NOT**, **SHOULD**, and **MAY** are normative.

| Term | Meaning |
|---|---|
| Graphical console session | A single-use, time-bounded WebSocket-to-TCP proxy session from a client to a guest's VNC or RDP server on the VM's hosting node. |
| Console ticket | A signed `HS256` JWT minted by `chv-webui-bff` and consumed once by `chv-agent`. |
| Guest address | The IPv4/IPv6 address resolved authoritatively by `chv-nwd` for the target VM's managed NIC. Never client-supplied. |
| Anti-SSRF egress guard | The `chv-agent` check ensuring the resolved guest IP belongs to the VM's `chv-nwd`-managed subnet and bridge before dialing TCP. |

## 3. BFF HTTP API Contract

### 3.1 Endpoint

```
POST /v1/vms/{vm_id}/graphical-console-session
```

### 3.2 Request JSON Schema

```json
{
  "protocol": "vnc",
  "port": 5900,
  "nic_id": "nic-0"
}
```

| Field | Type | Required | Rules |
|---|---|---|---|
| `protocol` | `"vnc" \| "rdp"` | Yes | MUST be `"vnc"` or `"rdp"`. Any other value MUST fail with `UNSUPPORTED_PROTOCOL` (`400`). |
| `port` | `number` (`u16`) | No | Defaults to `5900` for `"vnc"` and `3389` for `"rdp"`. MUST satisfy the protocol allowlist (§5.5) or fail with `PORT_NOT_ALLOWED` (`400`). |
| `nic_id` | `string` | No | Optional managed NIC identifier on the VM. Required when the VM has multiple managed NICs (§6.2). |

v1 always returns the edge-proxied WebSocket path
`/ws/vms/{node_id}/{vm_id}/graphical-console` to preserve ADR-044 (no direct
browser-to-agent URLs).

### 3.3 Response JSON Schema (`200 OK`)

```json
{
  "vm_id": "vm-0194...",
  "node_id": "node-a",
  "protocol": "vnc",
  "port": 5900,
  "url": "wss://chv.example.com/ws/vms/node-a/vm-0194.../graphical-console",
  "token": "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9...",
  "session_id": "0194...",
  "expires_at": "2026-12-28T12:01:00Z"
}
```

| Field | Type | Description |
|---|---|---|
| `vm_id` | `string` | Target VM identifier. |
| `node_id` | `string` | Hosting node identifier for the running VM. |
| `protocol` | `"vnc" \| "rdp"` | Negotiated guest protocol. |
| `port` | `number` (`u16`) | Allowlisted guest TCP port. |
| `url` | `string` | Edge-proxied WebSocket URL (`wss://.../ws/vms/{node_id}/{vm_id}/graphical-console`) to connect to. MUST NOT contain the `token` in the query string. |
| `token` | `string` | Signed graphical console JWT (§4). |
| `session_id` | `string` | Ticket `jti` (UUIDv7) for audit correlation. |
| `expires_at` | `string` | Token expiration timestamp in RFC 3339 UTC format. |

### 3.4 Authorization and Auditing

1. The caller MUST hold role `operator` or `admin`. Unauthenticated callers
   MUST receive `UNAUTHORIZED` (`401`); callers lacking role or ownership MUST
   receive `FORBIDDEN` (`403`).
2. The BFF MUST enforce VM ownership via `require_vm_owner` before minting a
   ticket.
3. The target VM MUST be in the `Running` state; otherwise the BFF MUST reject
   with `VM_NOT_RUNNING` (`409`).
4. Every ticket issuance MUST be durably recorded via `AuditTicket` in the
   transactional audit outbox, storing `session_id` (`jti`), `vm_id`,
   `node_id`, `username`, `protocol`, and `port` in the audit record's
   metadata/correlation fields (not as the outbox primary key).

## 4. Console Ticket (JWT) Contract

- **Algorithm:** `HS256`
- **Signing key:** `[secrets].console_jwt` (domain-separated via `aud`; MUST NOT
  reuse control-plane session or mTLS keys).

### 4.1 Required Claims

| Claim | Type | Requirement |
|---|---|---|
| `sub` | `string` | Target `vm_id`. MUST match the `{vm_id}` path parameter on the agent route. |
| `username` | `string` | Authenticated operator/admin username for agent-side audit logging. |
| `aud` | `string` | MUST be `"chv:gfx-console"`. |
| `exp` | `number` | Unix epoch seconds, set to `now + 60` seconds. |
| `jti` | `string` | Globally unique UUIDv7; used for single-use replay protection and audit correlation. |
| `proto` | `"vnc" \| "rdp"` | Requested guest protocol. |
| `port` | `number` (`u16`) | Allowlisted guest TCP port. |
| `nic_id` | `string` (optional) | Managed NIC identifier, if specified in the BFF request. |

### 4.2 Audience Isolation

- Graphical console tickets (`aud = "chv:gfx-console"`) MUST NOT be accepted by
  the serial console endpoint (`aud = "chv:console"`).
- Serial console tickets (`aud = "chv:console"`) MUST NOT be accepted by the
  graphical console endpoint.
- Any audience mismatch MUST be rejected with `UNAUTHORIZED` (`401`).

## 5. Agent WebSocket Transport Contract

### 5.1 Route

- **Agent route:** `GET /vms/{vm_id}/graphical-console`
- **Edge-proxied path:** `/ws/vms/{node_id}/{vm_id}/graphical-console`

### 5.2 Authentication Transport

- The client MUST present the console ticket as the raw JWT subprotocol via the
  `Sec-WebSocket-Protocol` header ONLY (`Sec-WebSocket-Protocol: <jwt>`,
  matching `new WebSocket(wsUrl, [token])` and `console_server.rs`).
- On acceptance, `chv-agent` MUST echo the accepted `<jwt>` in the
  `Sec-WebSocket-Protocol` response header per RFC 6455.
- Query-string tokens (e.g., `?token=...`) MUST be rejected with `UNAUTHORIZED`
  (`401`) and MUST NOT be logged.

### 5.3 Framing and Post-Upgrade Close Codes

- Binary WebSocket frames (`opcode 0x2`) MUST be mapped 1:1 to raw TCP bytes
  read from and written to the guest VNC/RDP server.
- Text WebSocket frames (`opcode 0x1`) MUST be rejected, and the agent MUST
  close the WebSocket connection with status code `1003` (`Unsupported Data`).
- Standard WebSocket control frames (`Ping`, `Pong`, `Close`) are handled per
  RFC 6455.

Post-upgrade WebSocket close codes:

| Close Code | Condition |
|---|---|
| `1001` | Target VM stopped or deleted while the console session was active. |
| `1003` | Client sent a text WebSocket frame (`opcode 0x1`). |
| `4408` | Session exceeded the 30-minute idle timeout. |
| `4502` | Guest TCP connection dropped or reset unexpectedly. |

### 5.4 Rate Limiting and Replay Protection

- **Rate limit:** `chv-agent` MUST enforce at most **1 connection per 2 seconds
  per VM**. Excess attempts MUST be rejected with `CONSOLE_RATE_LIMITED`
  (`429`).
- **Single-use replay protection:** `chv-agent` MUST maintain expiry-aware
  retention of consumed `jti` values at least until their `exp` timestamp and
  MUST fail closed under capacity pressure. Reusing a `jti` MUST be rejected
  with `UNAUTHORIZED` (`401`).

### 5.5 Port Allowlist

`chv-agent` MUST independently validate `(proto, port)` from the verified JWT
claims before dialing the guest:

| Protocol (`proto`) | Allowed TCP ports (`port`) |
|---|---|
| `vnc` | `5900..=5909` |
| `rdp` | `3389` |

Any other protocol or port MUST be rejected with `UNSUPPORTED_PROTOCOL` (`400`)
or `PORT_NOT_ALLOWED` (`400`).

### 5.6 Pre-Upgrade Validation Sequence

`chv-agent` MUST execute all of the following checks **before** completing the
WebSocket upgrade so that failures return structured HTTP error status codes
(§7) rather than post-upgrade WebSocket closes:

1. JWT signature, `exp`, `aud = "chv:gfx-console"`, `sub == {vm_id}`, and
   `(proto, port)` allowlist validation (`401` / `400`);
2. per-VM rate limit check (`429`);
3. single-use `jti` replay check (`401`);
4. connect-time VM `Running` state revalidation (`409` `VM_NOT_RUNNING`);
5. `chv-nwd` `ResolveVmAddress` call (`400` `AMBIGUOUS_VM_NIC` / `409`
   `GUEST_ADDRESS_UNAVAILABLE` / `503` `CONSOLE_ROUTE_UNAVAILABLE`);
6. anti-SSRF egress guard validation (`403` `EGRESS_TARGET_BLOCKED`);
7. guest TCP dial with a **5-second timeout** (`503`
   `CONSOLE_ROUTE_UNAVAILABLE`).

## 6. Node Network Address Resolution Contract (`chv-nwd`)

### 6.1 Proto-Level Contract

Field numbers are owned by the `.proto` definition when implemented.

```protobuf
enum AddressSource {
  ADDRESS_SOURCE_UNSPECIFIED = 0;
  DHCP_LEASE = 1;
  STATIC_RESERVATION = 2;
}

message ResolveVmAddressRequest {
  string vm_id = 1;
  optional string nic_id = 2;
}

message ResolveVmAddressResponse {
  string ip_address = 1;
  string subnet_cidr = 2;
  string bridge_name = 3;
  string mac_address = 4;
  AddressSource source = 5;
  optional string lease_expires_at = 6; // RFC 3339 UTC
}
```

### 6.2 Precedence and Fail-Closed Rules

1. **No client-supplied IPs:** Neither the BFF nor `chv-agent` MAY accept a
   guest IP address from the client. All guest addresses MUST come from
   `chv-nwd`.
2. **Multi-NIC ambiguity fails closed:** If `nic_id` is omitted and the VM has
   more than one managed NIC, `chv-nwd` MUST fail closed with
   `AMBIGUOUS_VM_NIC` (`400`).
3. **Source precedence:** For the selected NIC, an active `DHCP_LEASE` is
   primary; `STATIC_RESERVATION` is a bounded fallback used only when no active
   DHCP lease exists. Expired DHCP leases MUST NOT be returned.
4. **Unavailable address:** If no active DHCP lease or valid static reservation
   exists for the NIC, `chv-nwd` MUST fail closed with
   `GUEST_ADDRESS_UNAVAILABLE` (`409`).

## 7. Error Codes and Status Mapping

All error responses MUST use structured `chv-errors` codes:

| `chv-errors` Code | HTTP Status | Condition |
|---|---|---|
| `VM_NOT_RUNNING` | `409` | Target VM is not in `Running` state. |
| `CONSOLE_ROUTE_UNAVAILABLE` | `503` | Hosting node agent or proxy route is unreachable, or guest TCP dial failed. |
| `GUEST_ADDRESS_UNAVAILABLE` | `409` | `chv-nwd` has no active DHCP lease or static reservation for the target NIC. |
| `AMBIGUOUS_VM_NIC` | `400` | VM has multiple managed NICs and `nic_id` was not specified (enforced at BFF mint and fail-closed at `chv-agent`/`chv-nwd`). |
| `UNSUPPORTED_PROTOCOL` | `400` | `protocol` / `proto` is not `"vnc"` or `"rdp"`. |
| `PORT_NOT_ALLOWED` | `400` | `port` is outside the protocol's allowlist (§5.5). |
| `CONSOLE_RATE_LIMITED` | `429` | Per-VM WebSocket connection rate limit (1 per 2s) exceeded. |
| `UNAUTHORIZED` | `401` | Missing/invalid/expired/replayed JWT, wrong `aud`, or query-string token. |
| `FORBIDDEN` | `403` | Caller lacks `operator`/`admin` role or fails `require_vm_owner`. |
| `EGRESS_TARGET_BLOCKED` | `403` | `chv-agent` anti-SSRF egress guard rejected the resolved guest target (§8). |

## 8. Security and Audit Invariants

1. **Anti-SSRF egress guard:** Before dialing TCP, `chv-agent` MUST
   canonicalize IPv4-mapped IPv6 addresses (`::ffff:...`) to IPv4 and verify
   that `ip_address` returned by `chv-nwd` falls within `subnet_cidr`, belongs
   to a `chv-nwd`-managed `bridge_name` attached to the VM's NIC/tap, and is
   not an unspecified (`0.0.0.0` / `::`), loopback, link-local, multicast,
   broadcast, host-management, or metadata address. Violations MUST be rejected
   with `EGRESS_TARGET_BLOCKED` (`403`).
2. **TLS at edge:** All client connections MUST traverse TLS (`wss://`) at the
   edge proxy. Plaintext `ws://` MUST NOT be exposed on external interfaces.
3. **Single-use, short-lived JWTs:** Tickets expire after 60 seconds and are
   invalidated on first use via `jti` tracking. Tokens MUST NEVER appear in URLs
   or access logs.
4. **Transactional audit outbox with `jti` correlation:** BFF ticket issuance
   writes an `AuditTicket` record transactionally; `chv-agent` logs session
   start, close, and rejection events with the same `jti` (`session_id`) so
   end-to-end session lineage is reconstructible.

## 9. Compatibility and Versioning

- **Additive-only v1 evolution:** New optional request/response fields and
  additional allowlisted protocols MAY be added in v1 without breaking existing
  clients. Breaking changes to routes, claim names, framing, or error semantics
  require a new contract version (`v2`).
- **`virtio-vsock` transport:** Replacing or augmenting the node-local TCP dial
  with a `virtio-vsock` guest transport is a backward-compatible, agent-internal
  enhancement and does not change the BFF HTTP, JWT, or WebSocket wire contract.
- **Option 2 (`vhost-user-gpu`):** Native virtual GPU / framebuffer capture is
  not part of v1 and will extend or version this contract only if adopted in a
  future ADR.
