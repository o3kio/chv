# Graphical Console Proxy Component Specification

## Purpose

Defines the component boundaries, data flow, failure modes, and security invariants for the CHV v1 graphical console proxy. The proxy enables authenticated WebUI operators to access a running guest VM's graphical desktop (VNC or RDP) over a short-lived, single-use WebSocket tunnel without exposing guest networks or host bridges directly to browsers.

## Owner

`chv-webui-bff`, `chv-agent`, `chv-nwd`, `ui`

## Status

**Design only — not implemented or qualified.** No runtime code, proto RPCs, or UI components described in this specification have been shipped or qualified.

## Authority

- [ADR-057: Graphical Console Proxy](../adr/057-graphical-console-proxy.md)
- [CHV Graphical Console v1 Contract](../contracts/chv-graphical-console-v1.md)

---

## Claim Boundaries

### Claimed (v1 target design)

- **Option 1 cloud-image guest RDP/VNC proxy only:** Proxying raw binary VNC (RFB) or RDP TCP streams from a browser (`noVNC` / `IronRDP`) over WebSocket to a guest OS desktop server (`xrdp`, VNC server, or Windows Remote Desktop Services) provisioned inside the guest image.
- **Single-host bridge/tap reachability:** `chv-agent` dials the guest's resolved IPv4/IPv6 address on the local host's CHV-managed bridge/tap network where the VM is running.

### Not claimed (out of scope for v1)

- **No pre-boot, UEFI, BIOS, or ISO installer display:** Because v1 relies on a guest-side RDP/VNC service and a resolved guest IP address, graphical output is unavailable before the guest OS boots and starts its network and desktop services. Operators must use the existing serial console (`VmConsole.svelte`) for boot diagnostics and recovery.
- **No `vhost-user-gpu` or paravirtualized framebuffer:** Host-side virtual GPU display streaming is deferred to Option 2 (see [Deferred Option 2 Gate](#deferred-option-2-vhost-user-gpu-gate)).
- **No multi-host or cross-node overlay routing:** v1 does not proxy across nodes or traverse VXLAN/overlay networks to reach a guest on a different host; the WebSocket terminates on the `chv-agent` hosting the target VM.

---

## Architecture & Data Flow

```text
+-------------------------------------------------------------------------+
| Browser (ui/)                                                           |
|   noVNC (VNC) / IronRDP (RDP)                                           |
+------------------+----------------------------------+-------------------+
                   | 1. POST /v1/vms/:vm_id/          | 2. WSS upgrade
                   |    graphical-console-session     |    Sec-WebSocket-Protocol:
                   |    (session cookie / auth)       |    <jwt>
                   v                                  v
+----------------------------------+  +-----------------------------------+
| chv-webui-bff                    |  | Nginx Reverse Proxy               |
|  - RBAC + require_vm_owner       |  |  /ws/vms/{node_id}/{vm_id}/       |
|  - Verify VM state == Running    |  |      graphical-console            |
|  - Validate proto & port         |  +-----------------+-----------------+
|  - Write AuditTicket (outbox)    |                    |
|  - Mint HS256 JWT (60s, jti)     |                    v
+----------------------------------+  +-----------------------------------+
                                      | chv-agent (ConsoleServer)         |
                                      |  GET /vms/:vm_id/graphical-console|
                                      |  - Validate JWT + (proto, port)   |
                                      |  - Rate limit + jti replay guard  |
                                      |  - Revalidate VM Running          |
                                      |  - Egress guard + TCP dial (pre-  |
                                      |    upgrade) -> WS <-> TCP pump    |
                                      +---------+---------------+---------+
                                                |               |
                        3. gRPC ResolveVmAddress|               | 4. TCP dial (5s)
                           (vm_id, nic_id?)     |               |    <guest_ip>:<port>
                                                v               v
                                      +-----------------+  +--------------+
                                      | chv-nwd         |  | Guest VM     |
                                      | dnsmasq leases  |  | xrdp / VNC / |
                                      | + static rsvps  |  | Windows RDP  |
                                      +-----------------+  +--------------+
```

---

## Component Responsibilities

### 1. `chv-webui-bff`

Owns session authorization, audit ticketing, and short-lived token minting.

- **Endpoint:** `POST /v1/vms/:vm_id/graphical-console-session` (see [chv-graphical-console-v1.md](../contracts/chv-graphical-console-v1.md) for request/response schemas).
- **RBAC & ownership:** Requires `operator` or `admin` role and enforces `require_vm_owner` against the target `vm_id`.
- **VM power-state check:** Queries control-plane VM state and rejects requests unless the VM is `Running` (`409 Conflict` otherwise).
- **Protocol & port validation:** Validates requested `proto` (`vnc` or `rdp`) and guest `port` against the v1 allowlist (`vnc`: `5900..=5909`, default `5900`; `rdp`: `3389`, default `3389`); rejects unsupported protocols or disallowed ports with `400 Bad Request`.
- **Transactional audit outbox:** Inserts an `AuditTicket` record in the transactional outbox containing actor identity, `vm_id`, `node_id`, `proto`, `port`, and the minted token's `jti` before returning the token.
- **JWT minting:** Signs an HS256 JWT with exact claims:
  - `sub`: `vm_id`,
  - `username`: authenticated operator username,
  - `aud`: `"chv:gfx-console"` (distinct from the serial console audience),
  - `exp`: `now + 60s` (60-second TTL; no `iat` claim),
  - `jti`: unique **UUIDv7** for single-use replay protection and audit correlation,
  - `proto`: `"vnc"` or `"rdp"`,
  - `port`: validated guest TCP port,
  - `nic_id` (optional): target NIC identifier when explicitly selected for multi-NIC VMs.
- **URL generation:** In v1, always returns the proxied edge path `/ws/vms/{node_id}/{vm_id}/graphical-console` (never a direct browser→agent URL) to preserve ADR-044's control-plane/host-plane boundary.

### 2. `chv-agent` (`crates/chv-agent-core/src/console_server.rs`)

Owns WebSocket termination, token verification, egress enforcement, and the binary TCP proxy pump. All pre-connection checks (JWT validation, rate limiting, replay protection, VM `Running` revalidation, `ResolveVmAddress`, egress guard) and the guest TCP dial happen **before** the WebSocket upgrade so any failure returns an HTTP status code rather than an upgraded socket.

- **Endpoint:** `GET /vms/:vm_id/graphical-console`.
- **Token extraction:** Extracts the raw JWT exclusively from the `Sec-WebSocket-Protocol` header (`Sec-WebSocket-Protocol: <jwt>`, matching `new WebSocket(wsUrl, [token])` and `console_server.rs`). Tokens in URL query parameters are rejected and never logged.
- **JWT validation:** Verifies HS256 signature, expiration (`exp`), audience (`aud == "chv:gfx-console"`), and subject (`sub == vm_id`). MUST require `jti`, `username`, `proto`, and `port` claims (plus optional `nic_id`), and independently re-verify `(proto, port)` against the allowlist (`vnc`: `5900..=5909`, `rdp`: `3389`).
- **Rate limiting:** Enforces a per-VM connection rate limit of **1 connection per 2 seconds**.
- **Replay protection:** Tracks consumed `jti` values with expiry-aware retention at least until `exp` (no blind LRU eviction of unexpired tokens); fails closed under capacity pressure. Replayed `jti` tokens are rejected before dialing.
- **Connect-time VM `Running` revalidation:** Revalidates that the target VM is currently in the `Running` state before calling `ResolveVmAddress` and dialing the guest TCP socket (`409 Conflict` / `VM_NOT_RUNNING` otherwise).
- **Address resolution:** Calls `chv-nwd` `ResolveVmAddress(vm_id, nic_id?)` over local gRPC to obtain the guest's authoritative IP address, subnet CIDR, bridge name, and MAC address.
- **Egress guard:** Before opening a TCP socket, canonicalizes IPv4-mapped IPv6 addresses (`::ffff:0:0/96` → IPv4) and validates the resolved IP against strict egress rules:
  - Reject unspecified (`0.0.0.0`, `::`),
  - Reject loopback (`127.0.0.0/8`, `::1`),
  - Reject link-local (`169.254.0.0/16`, `fe80::/10`),
  - Reject multicast and broadcast addresses,
  - Reject host-assigned addresses (any address bound to host interfaces),
  - Reject foreign subnets (the resolved IP must fall within the subnet CIDR returned by `chv-nwd` for the VM's attached bridge).
- **TCP dial (pre-upgrade) & WebSocket pump (post-upgrade):**
  - Dials `<guest_ip>:<port>` with a **5-second TCP dial timeout** before completing the WebSocket upgrade (`503 Service Unavailable` / `CONSOLE_ROUTE_UNAVAILABLE` on dial failure or timeout).
  - After upgrade, runs a bidirectional binary WebSocket ↔ TCP pump (`Message::Binary` frames only; unexpected text frames close with WS `1003`).
  - Enforces a **30-minute idle timeout** (no traffic in either direction closes with WS `4408`).
  - If the guest TCP connection drops unexpectedly after upgrade, closes the WebSocket with WS `4502`.
  - Subscribes to VM lifecycle events and performs **clean shutdown** (WS close `1001` + TCP shutdown) immediately when the VM is stopped or deleted.

### 3. `chv-nwd` (`crates/chv-nwd-core`)

Owns authoritative guest IP resolution for locally attached VMs.

- **New gRPC RPC:** `ResolveVmAddress(vm_id, nic_id?)` (defined in `/proto` per [chv-graphical-console-v1.md](../contracts/chv-graphical-console-v1.md)).
- **Multi-NIC fail-closed rule:** If the VM has more than one attached NIC and `nic_id` is omitted, `ResolveVmAddress` MUST fail closed with `AMBIGUOUS_VM_NIC` (`400 Bad Request`) rather than guessing a NIC.
- **Lease lookup:** Reads `dnsmasq-<network_id>.leases` and matches entries against the selected NIC's MAC address.
- **Bounded fallback:** If no active DHCP lease is present, falls back to the CHV-managed static IP reservation for that VM/NIC (if configured). Does not perform arbitrary ARP scraping or untrusted guest-reported IP lookups.
- **Response fields:** Returns:
  - `ip_address` (resolved guest IP address),
  - `subnet_cidr` (the network's CIDR for egress-guard validation),
  - `bridge_name` (the local Linux bridge hosting the VM's tap device),
  - `mac_address` (the resolved NIC's MAC address),
  - `source` (`DHCP_LEASE` | `STATIC_RESERVATION`),
  - `lease_expires_at` (optional; present when `source == DHCP_LEASE`).

### 4. `ui/` (`ui/src/lib/components/vms/`)

Owns the operator-facing graphical console experience.

- **Placement:** Adds a **Graphical Console** tab alongside the existing serial console component (`VmConsole.svelte`).
- **Transport reuse:** Reuses the existing same-origin WebSocket URL validation helper and `new WebSocket(wsUrl, [token])` (`Sec-WebSocket-Protocol: <jwt>`) token transport pattern so tokens never appear in browser history or server access logs.
- **Client libraries:** Embeds `noVNC` for VNC sessions and `IronRDP` (WASM) for RDP sessions, selected according to the session's protocol.
- **Session expiry & reconnect:** Does not auto-mint tokens in a tight loop on disconnect; displays a clear disconnected/expired state with a manual **Reconnect** action that requests a fresh session from `chv-webui-bff`.

### 5. Guest Cloud-Image Provisioning

v1 requires no host-side display emulation or Cloud Hypervisor patches. Guest desktop services are provisioned via standard cloud-image automation:

- **Linux (`cloud-init`):** Install and enable `xrdp` (port `3389`) or a VNC server (e.g., `tigervnc-standalone-server` on port `5900`) via `packages` and `runcmd`, and allow the port in the guest firewall on the VM's primary interface.
- **Windows (`cloudbase-init` / `autounattend.xml`):** Enable Remote Desktop Services (`fDenyTSConnections = 0`), configure Network Level Authentication (NLA) as appropriate for `IronRDP`, and open TCP `3389` in Windows Defender Firewall.

---

## Failure Modes, Timeouts, and Resource Limits

### Error Conditions

All pre-connection checks and the guest TCP dial complete before the WebSocket upgrade, so pre-upgrade failures return standard HTTP status codes with contract §7 error codes. Post-upgrade disconnections use WebSocket close codes.

| Error Condition | Error Code / WS Close | HTTP / WS Status | Operator UX |
| --- | --- | --- | --- |
| Unauthenticated request or missing, malformed, expired, wrong-audience, or replayed `jti` JWT | `UNAUTHORIZED` | `401 Unauthorized` (BFF / agent) | "Console session expired or invalid — click Reconnect" |
| Missing `operator`/`admin` role or not VM owner | `FORBIDDEN` | `403 Forbidden` (BFF) | Permission error banner; console tab disabled or blocked |
| Unsupported protocol or disallowed port | `UNSUPPORTED_PROTOCOL` / `PORT_NOT_ALLOWED` | `400 Bad Request` (BFF / agent) | Inline validation error on protocol/port selector |
| Multi-NIC VM with `nic_id` omitted | `AMBIGUOUS_VM_NIC` | `400 Bad Request` (agent / `chv-nwd`) | "Select a specific NIC to open the graphical console" |
| Target VM is not `Running` | `VM_NOT_RUNNING` | `409 Conflict` (BFF / agent) | "VM must be running to open a graphical console" with link to Serial Console |
| `chv-nwd` cannot resolve guest IP (no lease or static reservation) | `GUEST_ADDRESS_UNAVAILABLE` | `409 Conflict` (agent) | "Guest IP not yet available; check guest boot progress in Serial Console" |
| Egress guard rejects resolved IP (unspecified, loopback, link-local, multicast, broadcast, host, foreign subnet) | `EGRESS_TARGET_BLOCKED` | `403 Forbidden` (agent) | "Blocked by console egress policy" (logged as security warning) |
| Per-VM rate limit exceeded (>1 conn / 2s) | `CONSOLE_RATE_LIMITED` | `429 Too Many Requests` (agent) | "Too many connection attempts — wait a moment and retry" |
| Agent unreachable or guest TCP dial failure / 5s dial timeout | `CONSOLE_ROUTE_UNAVAILABLE` | `503 Service Unavailable` (proxy / agent) | "Guest desktop service unreachable on `<port>`; verify RDP/VNC is running" |
| VM stopped or deleted during active session (post-upgrade) | WS close `1001` | WS `1001` (agent) | "VM is no longer running — console disconnected" |
| Unexpected text frame received on binary console stream (post-upgrade) | WS close `1003` | WS `1003` (agent) | "Protocol error — click Reconnect" |
| 30-minute idle timeout reached (post-upgrade) | WS close `4408` | WS `4408` (agent) | "Session closed due to inactivity — click Reconnect" |
| Guest TCP connection dropped during active session (post-upgrade) | WS close `4502` | WS `4502` (agent) | "Guest desktop connection dropped — click Reconnect" |

### Timeouts & Resource Limits

| Parameter | Value | Enforced By |
| --- | --- | --- |
| JWT TTL (`exp = now + 60s`) | 60 seconds | `chv-webui-bff` (mint), `chv-agent` (verify) |
| Per-VM connection rate limit | 1 connection / 2 seconds | `chv-agent` |
| Replay protection retention | Expiry-aware `jti` retention at least until `exp` (fail-closed under capacity pressure) | `chv-agent` |
| Guest TCP dial timeout | 5 seconds | `chv-agent` |
| Proxy idle timeout | 30 minutes | `chv-agent` |

---

## Security & Audit Invariants

1. **No SSRF:** `chv-agent` never accepts a caller-supplied IP address. The destination IP is resolved authoritatively by `chv-nwd` from local `dnsmasq` leases or CHV-managed static reservations, canonicalized from IPv4-mapped IPv6 (`::ffff:0:0/96`), and must pass the egress guard (non-unspecified, non-loopback, non-link-local, non-multicast, non-broadcast, non-host, within the VM's bridge subnet CIDR).
2. **No query-string tokens:** Raw JWTs are transmitted exclusively via `Sec-WebSocket-Protocol: <jwt>` to prevent leakage into Nginx access logs, proxy logs, and browser history.
3. **Strict audience separation:** Graphical console tokens use `aud = "chv:gfx-console"` and cannot be replayed against the serial console endpoint (and vice versa).
4. **End-to-end audit correlation via `jti`:** Every session mint writes a transactional `AuditTicket` outbox entry containing `jti` (UUIDv7), actor (`username`), `vm_id`, `node_id`, `proto`, and `port`. `chv-agent` logs the same `jti` on WebSocket accept, egress check, TCP connect, and disconnect so control-plane authorization and host-plane data access correlate deterministically.

---

## Deferred Option 2 (`vhost-user-gpu`) Gate

Pre-boot, UEFI, and ISO-installer graphical display requires a host-side paravirtualized display backend (`vhost-user-gpu` / `virtio-gpu`) rather than guest-side RDP/VNC. Option 2 is explicitly deferred and gated on:

- **Upstream Cloud Hypervisor support:** Stable, production-ready `vhost-user-gpu` display support in Cloud Hypervisor.
- **Opt-in per-VM at boot:** VMs must explicitly opt into a virtual GPU device at boot time so headless workloads incur zero memory or attack-surface overhead.
- **On-demand WebSocket streamer:** A dedicated per-VM display streamer spawned only when an authorized operator attaches, reusing the same `chv-webui-bff` RBAC, `AuditTicket`, and `Sec-WebSocket-Protocol` JWT architecture established in v1.
