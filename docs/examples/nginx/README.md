# CHV nginx Example

This directory contains a reference **proxy-only** nginx configuration for the
CHV Web UI/API and the `/ws/` serial-console proxy.

## File

- **`chv-ui.conf`** — Single-server proxy-only TLS edge for the CHV Web UI.

## Scope: when nginx is (and is not) required

Basic WebUI/API access does **not** require nginx. The `chv-controlplane`
binary serves the UI, the SPA fallback, cache headers, security/CSP headers,
and the BFF/API itself when `[webui] enabled = true` is set in
`/etc/chv/controlplane.toml`, and it supports binary-served TLS via
`[http_tls]` (the quick-install default). The example below is needed only for
the `/ws/` serial-console proxy, which the binary does not implement (#447).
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

## WebSocket Console Routing

The configuration supports two console access modes.

### Direct Mode

The BFF returns a full `ws://` or `wss://` URL. The browser connects directly to the hypervisor node. Enable this by setting `agent_ws_address` for each node in the CHV database.

### Proxied Mode (Default)

The BFF returns a relative path including `node_id`:
```
/ws/vms/{node_id}/{vm_id}/console
```

The console ticket is delivered separately and sent in the
`Sec-WebSocket-Protocol` header (#660), so it does not appear in the URL,
access logs, or browser history. nginx forwards the header by default.

nginx routes to the correct backend using a `map` block. Edit the `map $request_uri $ws_backend` section in `chv-ui.conf` and add one entry per node:

```nginx
map $request_uri $ws_backend {
    default              127.0.0.1:8444;
    ~^/ws/vms/node-1/   192.168.1.10:8444;
    ~^/ws/vms/node-2/   192.168.1.11:8444;
    ~^/ws/vms/node\.3/  192.168.1.12:8444;
}
```

Map values **must be `IP:port` literals**: this edge configures no nginx
`resolver`, so a hostname value fails at request time with 502
`no resolver defined`.

Map keys are PCRE regexes matched against the raw `$request_uri` (original
path plus query string), evaluated top-to-bottom. Node ids accepted by the
installers and minted by `scripts/gen-node-bootstrap-cert.sh` match
`^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$`; among those characters only
`.` is a PCRE metacharacter, so escape it as `\.` (for example `node\.3`).
The control-plane `NodeId`/enrollment path does not enforce that character
set: for an existing or hand-minted node id containing other PCRE
metacharacters, escape every PCRE metacharacter in the map key and validate
with `nginx -t`. Use canonical unencoded node ids in URLs: percent-encoded
variants (for example `node%2D3`) do not match the regex entry and fall
through to `default`.

On a `scripts/install.sh` host, the generated site file is installer-managed and rewritten on reruns; put per-node mappings in the create-once drop-in `/etc/nginx/conf.d/chv-console-backends.conf` instead (it defaults to the single-host `127.0.0.1:8444` backend and is preserved across reruns). Do not define a second `map $request_uri $ws_backend` in another included file.

## Security Notes

- TLS/WSS is the default: this edge serves HTTPS on `:443`, redirects `:80`
  with a `301`, and emits `Strict-Transport-Security` when configured.
- Keep `/etc/chv/certs/edge.key` root-only (`0600`) and never serve `/internal/`
  through the edge.
- Keep the edge proxy-only: the binary owns UI serving and the hash-bearing CSP.
  Never add a per-build CSP hash override to nginx; a UI rebuild changes the
  inline-bootstrap hash, and the binary recomputes it on restart.
- In proxied mode, agent console ports do not need to be exposed to the browser — only nginx needs to reach them. Restrict console ports (`8444` default) to the nginx/control-plane host or trusted management network with a firewall; never expose them to untrusted networks (ADR-029). Cross-host loopback console relay to the controller is tracked in #1348.
- For large clusters, consider OpenResty/Lua or a dedicated API gateway instead of static map entries.

## Full Documentation

See `docs/DEPLOYMENT.md` for the complete deployment guide.
