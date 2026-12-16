# CHV nginx Example

This directory contains a reference nginx configuration for serving the CHV Web UI and proxying API / WebSocket traffic.

## File

- **`chv-ui.conf`** — Single-server configuration for the CHV Web UI.

## Quick Start

The example terminates TLS on `:443` by default and redirects `:80` to HTTPS
(decision D7). Provide the edge certificate and key at
`/etc/chv/certs/edge.crt` (mode `0644`) and `/etc/chv/certs/edge.key` (mode
`0600`), for example the material written by `scripts/install.sh`, or edit the
paths in the file. Set `CHV_COOKIE_SECURE=1` in `/etc/chv/webui.env` (or the
service environment) so session cookies carry `Secure`.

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
}
```

The regex extracts the node from the request URI and selects the IP:port of that node's agent console server.

## Security Notes

- TLS/WSS is the default: this edge serves HTTPS on `:443`, redirects `:80`
  with a `301`, and emits `Strict-Transport-Security` when configured.
- Keep `/etc/chv/certs/edge.key` root-only (`0600`) and never serve `/internal/`
  through the edge.
- In proxied mode, agent console ports do not need to be exposed to the browser — only nginx needs to reach them.
- For large clusters, consider OpenResty/Lua or a dedicated API gateway instead of static map entries.

## Full Documentation

See `docs/DEPLOYMENT.md` for the complete deployment guide.
