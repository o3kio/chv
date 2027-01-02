# CHV nginx Example

This directory contains a reference **proxy-only** nginx configuration for the
CHV Web UI/API and the same-origin `/ws/` serial-console bridge.

Direct `[http_tls]` support covers basic WebUI/API only. The same-origin WebSocket route exists, but browser and `chvctl` serial console and boot-log access require the installed proxy-only nginx TLS edge under the current support policy (#1345). The managed relay remains default-off and unqualified.

## File

- **`chv-ui.conf`** — Single-server proxy-only TLS edge for the CHV Web UI.

## Scope: when nginx is (and is not) required

Basic WebUI/API access does **not** require nginx. The `chv-controlplane`
binary serves the UI, the SPA fallback, cache headers, security/CSP headers,
the BFF/API, and the same-origin console WebSocket bridge itself when
`[webui] enabled = true` is set in `/etc/chv/controlplane.toml`, and it supports
binary-served TLS via `[http_tls]` (the quick-install default). The example
below is the nginx TLS edge for operators who terminate browser TLS in nginx.
See [Serving the Web UI in package mode](../../DEPLOYMENT.md#serving-the-web-ui-in-package-mode).

## Quick Start

Enable the UI in `/etc/chv/controlplane.toml` (manual deployments serving from
`/opt/chv/ui` must set `dir` explicitly because the config default is
`/usr/share/chv/ui`):

```toml
[webui]
enabled = true
dir = "/opt/chv/ui"
```

The example terminates TLS on `:443` by default and redirects `:80` to HTTPS
(decision D7). Provide the edge certificate and key at
`/etc/chv/certs/edge.crt` (mode `0644`) and `/etc/chv/certs/edge.key` (mode
`0600`), for example the material written by `scripts/install.sh`, or edit the
paths in the file. Set `CHV_COOKIE_SECURE=1` in `/etc/chv/webui.env` (or the
service environment) so session cookies carry `Secure`.

The example does not serve static files and does not set or override
`Content-Security-Policy`: the binary computes per-build inline-bootstrap
script hashes for the served `index.html` (#1345). Do not reintroduce a
static `root`/`try_files` or a hard-coded CSP hash in nginx; replacing the UI
tree on disk requires restarting `chv-controlplane` so it recomputes the hashes.

```bash
sudo install -d -m 0750 -o root -g root /etc/chv/certs
# copy or generate edge.crt / edge.key under /etc/chv/certs/ (never world-readable)
sudo cp chv-ui.conf /etc/nginx/sites-available/chv
sudo ln -sf /etc/nginx/sites-available/chv /etc/nginx/sites-enabled/chv
sudo rm -f /etc/nginx/sites-enabled/default
sudo nginx -t
sudo systemctl restart nginx
```

Serving plaintext HTTP requires replacing this configuration with an explicit
plaintext config and accepting that HSTS and Secure-cookie guarantees are
unavailable.

## Serial Console and Boot-Log Routing

The managed path is same-origin through the BFF:

```
/ws/vms/{node_id}/{vm_id}/console
```

The BFF returns this relative path once the managed relay gate is satisfied:
hardened console-ticket signing is configured on the control plane and the
owning node advertises `console.rpc-v1`. The BFF validates the session and VM
ownership, validates the short-lived single-use node-scoped ticket sent in the
`Sec-WebSocket-Protocol` header (#660), and streams console frames to the
owning agent over the **existing** control-plane → agent mTLS gRPC transport
(`[agent.grpc]`, default `:9443`) on multi-host or the existing Unix socket on
single-host. Remote boot-log reads (`POST /v1/vms/console`) use the same
existing agent channel to read the owning node's bounded `console.log` tail;
they are not a control-plane-local filesystem read.

There is **no new node port** for this feature. nginx matches
`/ws/vms/{node_id}/{vm_id}/console`, forwards the URI unchanged (do not rewrite
or strip the node id) to the BFF on `127.0.0.1:8080`, and preserves the
WebSocket upgrade headers and long read/send timeouts. The ticket remains in
`Sec-WebSocket-Protocol` and never appears in the URL, access logs, or browser
history. nginx forwards that header by default.

### Legacy / Direct Mode

`console_bind = "127.0.0.1:8444"` remains the loopback default for all-in-one
and node roles. Never expose `:8444`: the agent console listener is plain
HTTP/WS and is not part of the managed browser path. Restrict the existing
management mTLS port (`:9443`) to the control-plane/management network with a
firewall; never open `8444` remotely for this feature.

Two legacy/direct mechanisms are preserved only for explicit operator
compatibility and are **not** required or configured by default:

- `agent_ws_address` on a node lets the BFF return a direct browser
  `ws://`/`wss://` URL to that node's agent console listener **only** when
  the operator explicitly sets the default-off
  `console_legacy_direct_enabled = true` in `controlplane.toml`. This is
  legacy/opt-in and discouraged; an invalid address is a typed refusal, and
  it requires browser reachability and operator-managed TLS/firewall
  protection for the plain agent listener.
- `/etc/nginx/conf.d/chv-console-backends.conf` (and inline
  `map $request_uri $ws_backend` blocks in older example configs) routed
  `/ws/vms/{node_id}/...` directly to per-node `IP:8444` agent backends.
  Installer reruns preserve this create-once drop-in for compatibility, but the
  managed site no longer references it and does not require per-node `IP:8444`
  entries. Remove the drop-in once no legacy mapping depends on it.

Legacy map entries used PCRE regexes matched against raw `$request_uri`, with
`IP:port` literal values because those old configs had no nginx `resolver`
(hostnames failed with `502 "no resolver defined"`), and required escaping PCRE
metacharacters in node ids. None of that is needed for the managed path.

Multi-host console/boot-log through the managed bridge is
**[CODE-SUPPORTED, UNQUALIFIED]** until live multi-host qualification evidence
exists (including UDS/mTLS, cross-node ticket rejection, replay, revocation,
credential rotation, old-agent refusal, VM-stop drain, reconnect/backpressure,
and no-`:8444` firewall evidence). Do not present it as production-qualified.

## Security Notes

- TLS/WSS is the default: this edge serves HTTPS on `:443`, redirects `:80`
  with a `301`, and emits `Strict-Transport-Security` when configured.
- Keep `/etc/chv/certs/edge.key` root-only (`0600`) and never serve `/internal/`
  through the edge.
- Keep the edge proxy-only: the binary owns UI serving and the hash-bearing CSP.
  Never add a per-build CSP hash override to nginx; a UI rebuild changes the
  inline-bootstrap hash, and the binary recomputes it on restart.
- Keep `console_bind = "127.0.0.1:8444"` loopback-only; never expose `8444`.
  Only the existing management mTLS port (`:9443`) may be reachable from the
  control plane to nodes, restricted to the control-plane/management network.
- The browser sees only the TLS edge. The console ticket is short-lived,
  single-use, and node-scoped and travels only in `Sec-WebSocket-Protocol`;
  the agent revalidates it together with mTLS/credential identity.

## Full Documentation

See `docs/DEPLOYMENT.md` for the complete deployment guide and ADR-029 for the
boundary/security invariants.
