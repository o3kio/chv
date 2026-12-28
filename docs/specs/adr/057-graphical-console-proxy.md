# ADR-057 — Graphical Console Proxy for Cloud-Image Guests

## Status

**Proposed (2026-12-28) — Design only; not implemented or qualified.**

Relationship to existing decisions:

- **Preserves** [ADR-002](002-control-plane-boundary.md). Control-plane/BFF requests
  never bypass `chv-agent` to talk to guests or `chv-nwd` directly; `chv-agent`
  remains the sole node-side ingress and resolves guest addresses locally through
  `chv-nwd`.
- **Preserves** [ADR-044](044-webui-architecture-boundary.md). The browser never
  connects directly to `chv-agent` or to guest VMs; session minting goes through
  the BFF and WebSocket traffic traverses the authenticated edge proxy.
- **Specified in detail by**
  [`graphical-console-spec.md`](../component/graphical-console-spec.md) (component
  behavior, failure modes, and UI integration) and
  [`chv-graphical-console-v1.md`](../contracts/chv-graphical-console-v1.md) (wire
  contract, JWT claims, and gRPC schema).

## Context

1. **Cloud Hypervisor v53 is serial-only by design.** Cloud Hypervisor v53
   intentionally omits legacy VGA emulation and built-in VNC/SPICE servers to keep
   its VMM attack surface minimal. CHV's existing console path
   (`GET /v1/vms/:vm_id/console-url` → `chv-agent` `GET /vms/:vm_id/console`) is
   therefore serial-only.
2. **CHV targets cloud-image guests.** Primary CHV workloads are cloud-image
   guests—Linux with `cloud-init` and Windows with `cloudbase-init` /
   `autounattend.xml`—that obtain IP addresses via `chv-nwd` DHCP and can automate
   guest-side VNC or RDP enablement as part of provisioning.
3. **In-browser graphical access is needed without expanding the VMM stack.**
   Operators and desktop/Windows workloads require an in-browser graphical console
   without adopting QEMU or maintaining a custom Cloud Hypervisor fork.

## Decision

### 1. Option 1 (Selected for v1): Guest-Side RDP/VNC via Authenticated `chv-agent` WebSocket-to-TCP Proxy

For v1, CHV provides in-browser graphical console access by proxying WebSocket
streams from the browser through the edge proxy and `chv-agent` to guest-side VNC
or RDP services over TCP:

- **BFF session endpoint:** `POST /v1/vms/:vm_id/graphical-console-session`.
  - **RBAC:** Requires `operator` or `admin` role plus `require_vm_owner`.
  - **Audit:** Every session issuance is durably audited via `AuditTicket` in the
    transactional audit outbox before returning a token.
- **Agent WebSocket endpoint:** `GET /vms/:vm_id/graphical-console`. Browser
  clients always connect through the proxied edge path
  `/ws/vms/{node_id}/{vm_id}/graphical-console` (no direct browser→agent URL in
  v1, preserving [ADR-044](044-webui-architecture-boundary.md)).
- **Supported protocols and browser clients:**
  - `vnc`: guest TCP ports `5900..=5909`, rendered with `noVNC` in the browser.
  - `rdp`: guest TCP port `3389`, rendered with `IronRDP` (WASM) in the browser.
- **Session token and transport security:**
  - HS256 JWT signed with `[secrets].console_jwt`.
  - Distinct audience `chv:gfx-console` so graphical console tokens cannot be
    replayed against the serial console (`chv:console`) or vice versa.
  - 60-second TTL, UUIDv7 `jti`, and single-use replay protection enforced by
    `chv-agent` via expiry-aware retention of consumed `jti` values at least
    until `exp`, failing closed under capacity pressure.
  - Per-VM rate limit of 1 connection per 2 seconds.
  - Transported strictly via `Sec-WebSocket-Protocol`: the client offers the raw
    JWT as the WebSocket subprotocol (`new WebSocket(wsUrl, [token])`) and
    `chv-agent` echoes it, matching existing `ConsoleServer` / `ConsoleSession`
    behavior. Tokens are never passed in the URL query string, preventing
    leakage in proxy logs, browser history, or referrer headers.

### 2. Authoritative Guest-IP Resolution & Anti-SSRF Boundary

Because `chv-agent` opens an outbound TCP connection on behalf of an authenticated
user, the proxy enforces a strict anti-SSRF boundary:

- **No client-supplied destination IP.** The client specifies only `vm_id`,
  protocol/port within the allowlist, and an optional `nic_id`.
- **Authoritative local resolution.** `chv-agent` resolves the guest IP locally
  via a new `chv-nwd` gRPC RPC `ResolveVmAddress(vm_id, nic_id?)`, using active
  `dnsmasq` DHCP leases (`DHCP_LEASE`) matching the VM's attached MAC/NIC as the
  primary source, with CHV-managed static reservations (`STATIC_RESERVATION`) as
  a bounded fallback.
- **Fail-closed semantics & connect-time revalidation.** `chv-agent` revalidates
  that the VM is `Running` at WebSocket connect time before calling
  `ResolveVmAddress` or dialing TCP (closing the 60-second TOCTOU window between
  token issuance and connection). Connection setup is refused if the VM is not
  `Running`, if the resolved address is absent or stale, or if a multi-NIC VM is
  requested without an explicit `nic_id`.
- **Strict egress guard.** Before dialing, `chv-agent` canonicalizes IPv4-mapped
  IPv6 addresses and rejects loopback, link-local, unspecified, multicast,
  broadcast, host IPs, and addresses outside the VM's attached CHV network
  subnet. Only allowlisted protocol ports (`5900..=5909` for `vnc`, `3389` for
  `rdp`) may be dialed.

### 3. Future Transport Evolution (`virtio-vsock`)

For future isolated or VXLAN tenant networks where the host lacks L3 reachability
to guest IP addresses, proxying over `virtio-vsock` is the designated transport
evolution path. Keeping guest-address resolution and dialing encapsulated inside
`chv-agent` allows `virtio-vsock` to be introduced later without changing the BFF
API, JWT contract, or WebUI client.

### 4. Option 2 (`vhost-user-gpu`) — Deferred, Opt-In Gate

Host-side GPU/framebuffer virtualization via `vhost-user-gpu` is explicitly
deferred for v1:

- **Re-evaluation trigger:** Revisit only if real operator demand exceeds
  cloud-image workflows (for example, interactive ISO installers or pre-boot
  UEFI/BSOD diagnostics).
- **Technical constraint:** `vhost-user-gpu` is a PCI device and must be attached
  at VM boot for opt-in VMs (`display = "gpu"`), whereas VNC/WebSocket streaming
  can be started on demand.
- **Upstream gate:** Adoption is gated on upstream Cloud Hypervisor
  `vhost-user-gpu` support; CHV will not maintain a custom Cloud Hypervisor fork.

## Consequences

### Positive

- Delivers in-browser VNC (`noVNC`) and RDP (`IronRDP` WASM) access for Linux and
  Windows cloud-image guests without adding QEMU or forking Cloud Hypervisor.
- Preserves the control-plane and WebUI trust boundaries
  ([ADR-002](002-control-plane-boundary.md),
  [ADR-044](044-webui-architecture-boundary.md)) and reuses existing node daemon
  ownership (`chv-nwd` for address truth, `chv-agent` for node-local execution).
- Leaves a clean upgrade path to `virtio-vsock` for host-isolated tenant networks
  without breaking the BFF/UI contract.

### Negative

- Requires the guest OS to boot, obtain a CHV-managed IP address, and run a VNC
  or RDP server; it cannot display pre-boot firmware, bootloaders, kernel panics,
  or Windows BSODs.
- Adds a new `chv-nwd` RPC (`ResolveVmAddress`) and WebSocket-to-TCP proxy surface
  in `chv-agent` that must be hardened and maintained.
- Browser-side `IronRDP` WASM increases frontend bundle/asset complexity compared
  to serial-only console support.

### Security & Qualification Boundaries

- **Design-only status:** No implementation or qualification is claimed by this
  ADR. Implementation must satisfy the fail-closed anti-SSRF, single-use JWT
  replay, rate-limiting, and `AuditTicket` requirements defined here and in
  [`chv-graphical-console-v1.md`](../contracts/chv-graphical-console-v1.md).
- **Credential boundary:** Guest-level VNC/RDP authentication remains the
  responsibility of the guest OS and operator; the CHV JWT authorizes only the
  proxied transport session to the resolved VM port.
- **Network reachability:** v1 assumes host-to-guest L3 reachability on the
  VM's CHV-managed bridge/network; isolated overlays without host L3 reachability
  are out of scope until the `virtio-vsock` evolution is implemented.

## Cross-References

- Component specification: [`../component/graphical-console-spec.md`](../component/graphical-console-spec.md)
- Wire & API contract: [`../contracts/chv-graphical-console-v1.md`](../contracts/chv-graphical-console-v1.md)
- Control-plane boundary: [ADR-002](002-control-plane-boundary.md)
- WebUI architecture boundary: [ADR-044](044-webui-architecture-boundary.md)
