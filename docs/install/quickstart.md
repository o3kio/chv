# CHV Quickstart (single host)

This is the canonical path from a fresh Ubuntu 24.04 amd64 host to a working
CHV deployment: Web UI, enrolled node, default network, and a test VM — one
command, about 10–15 minutes. Tier: `[QUALIFIED — KVM-VERIFIED]` for the
`scripts/install.sh` path on Ubuntu 24.04 amd64 (the path is qualified; the
current candidate is not qualified and its Stage C window is open, day 1
recorded and not complete; see
[current release status](../release/current-status.md)). For
the no-nginx lab variant, read the
[comparison](#choosing-installsh-vs-quick-installsh) at the end.

## 1. What you get

- **Control plane** (`chv-controlplane`) serving the API and the static Web UI
  from `127.0.0.1:8080`, plus the other three systemd daemons: `chv-agent`,
  `chv-stord`, `chv-nwd`.
- **nginx as a proxy-only TLS edge** on `:443` (with `:80` redirecting to
  HTTPS via 301 and HSTS on HTTPS responses). The binary serves the UI; nginx
  terminates TLS, forwards UI/API and `/ws/vms/{node_id}/{vm_id}/console`
  unchanged to the BFF on loopback `127.0.0.1:8080` (preserving WebSocket
  headers and long timeouts; `/internal/` returns 404). Remote serial console
  and boot-log ride the existing control-plane → agent mTLS gRPC
  (`[agent.grpc]`, default `:9443`) on multi-host and the existing Unix socket
  on single-host, bridged by the BFF behind the TLS edge — **no new node
  port**. `console_bind = "127.0.0.1:8444"` remains the loopback default and
  must not be exposed; only existing management mTLS `:9443` may be reachable
  from the control plane to nodes, restricted to the control-plane/management
  network, and never open `8444` remotely. The managed relay stays gated on
  hardened console-ticket signing keys and the owning node advertising
  `console.rpc-v1`. **The installer does not generate or configure those
  keys**; operators must manually provision a CP-only Ed25519 private key
  (`[secrets] console_ticket_signing_key_path` in `controlplane.toml`) and
  copy only its public verification key to each agent
  (`[secrets] console_ticket_verify_key_path` in `agent.toml`) — see
  [OPERATIONS.md § Console and boot-log ticket signing keys](../OPERATIONS.md#console-and-boot-log-ticket-signing-keys-1348).
  Until then console/boot-log fail closed with typed
  `CONSOLE_ROUTE_UNAVAILABLE`. Legacy `agent_ws_address`,
  `?proxied=false`, and the deprecated create-once
  `/etc/nginx/conf.d/chv-console-backends.conf` map require explicit
  default-off `console_legacy_direct_enabled = true` opt-in.
- **An enrolled local node**, reporting `TenantReady`.
- **A seeded `default` network** on `10.200.0.0/24` with gateway `10.200.0.1`,
  materialized by `chv-nwd` on its own `br-<id>` bridge. It is the only owner
  of the gateway address.
- **A `dev-vm-1` VM**: 1 vCPU, 512 MB, 10 GB disk, attached to the default
  network. It is created with desired power state `Running`, so the
  orchestrator starts it; confirm the power state in the UI (step 7).
- **TLS material** under `/etc/chv/certs/` (CHV CA, service certs, and a
  CHV-CA-signed `edge.crt`/`edge.key` with localhost/127.0.0.1/hostname/local-IP
  SANs), `CHV_COOKIE_SECURE=1` in `/etc/chv/webui.env`, a seeded `admin` user
  with forced password rotation, and a one-time node-enrollment bootstrap
  token.

## 2. Supported envelope

| Dimension | Quickstart support |
|---|---|
| Host OS | Ubuntu 24.04 (noble) amd64 — qualified, `[QUALIFIED — KVM-VERIFIED]`; Ubuntu 22.04 amd64 is build-supported, not qualified |
| Architecture | `x86_64` / `amd64` only; arm64 fails closed before install |
| Privileges | `root` (the installer refuses otherwise) |
| Virtualization | KVM with a working `/dev/kvm` |
| VMM | Cloud Hypervisor v53.0 + `ch-remote` 53.0; the installer keeps a host pair already at that pin and replaces anything else |
| Firmware | Cloud Hypervisor edk2 UEFI `ch-97eeb7b09` (`CLOUDHV.fd`, 4194304 bytes, SHA-256 verified) at `/var/lib/chv/hypervisor-fw`; a mismatch is replaced, and a failed verified replacement aborts the install |
| Console | Serial console through the `:443` HTTPS edge (`wss://`) only |

A local firmware image is never picked up implicitly from `/root/CLOUDHV.fd`.
Set `INSTALL_CHV_FIRMWARE_OVERRIDE` explicitly to use one (the regular file
itself, not a symlink; a bad path is fatal); the installer records its
size/digest in root-owned `/etc/chv/firmware-provenance.json` and warns that
custom firmware is unqualified. See
[the installer reference](installer-reference.md#trust-and-verification).

Nothing else is a support claim; see [the compatibility matrix](README.md#compatibility-matrix)
and [`docs/DEPLOYMENT-ARCHITECTURE.md` §7](../DEPLOYMENT-ARCHITECTURE.md#7-supported-envelope).

## 3. Prerequisites checklist

```bash
# x86_64, KVM, root
uname -m                                  # expect: x86_64
ls -l /dev/kvm                            # must exist
test -r /dev/kvm && test -w /dev/kvm && echo "kvm ok"
id -u                                     # expect: 0 (use sudo -i)

# outbound HTTPS: GitHub (API + release assets) and the Ubuntu image host
curl -fsSI https://api.github.com >/dev/null && echo "github ok"
curl -fsSI https://cloud-images.ubuntu.com/ >/dev/null && echo "images ok"

# the ports the stack binds must be free
ss -ltnp | grep -E ':(80|443|8080|8443|8444|9101|9102|9103|9901)\b' \
  || echo "ports free"

# no existing owner of the seeded gateway
ip -4 addr show | grep '10.200.0.1/' || echo "gateway free"
```

The installer does not preflight the ports; a conflict surfaces later as a
failing service. Ports and their services are listed in
[`docs/DEPLOYMENT.md` § Default Ports](../DEPLOYMENT.md#default-ports).

**About the legacy bridge.** `INSTALL_CHV_BRIDGE_IFACE` (default `ens19`) is
used only by the legacy `INSTALL_CHV_NO_SEED=1` path. `INSTALL_CHV_BRIDGE_NAME`
(default `chvbr0`) names the legacy bridge; the seeded path uses it only to
remove that bridge and its state. With seeding enabled — the default —
`chv-nwd` owns the gateway on `br-<id>` and the installer keeps IPv4
forwarding plus a subnet-wide `MASQUERADE` rule, so you do not need the uplink
name. The installer also removes CHV's own legacy `chvbr0`, its persisted
network config, and its NAT rules, so a `chvbr0` left by an earlier CHV install
is not a blocker. It cannot remove a different process or bridge that owns
`10.200.0.1`; if the prerequisite check finds one, remove it first (see
[uninstall](uninstall.md)).

## 4. Install

```bash
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh | sudo INSTALL_CHV_VERSION=0.4.0-rc.23 bash -s
```

- **Use `bash`, not `sh`.** The installer sets `set -o pipefail`, which dash
  (Ubuntu's `sh`) rejects.
- **The version is pinned on purpose.** Until `0.4.0` is stable, an unpinned
  run resolves `0.3.0`, which predates the binary-served Web UI and the
  proxy-only nginx shape, so `/` would not serve the current UI. See
  [current release status](../release/current-status.md) before changing it;
  the pinned candidate is **not qualified**.

Optional network overrides (environment variables, placed before `bash -s`):

| Variable | Default | Effect |
|---|---|---|
| `INSTALL_CHV_BRIDGE_CIDR` | `10.200.0.1/24` | Gateway address and subnet of the seeded `default` network |
| `INSTALL_CHV_NO_SEED` | `0` | `1` skips the default network and `dev-vm-1`, and keeps the legacy bridge path |
| `INSTALL_CHV_BRIDGE_NAME` | `chvbr0` | Legacy bridge name; the seeded path cleans up this bridge |
| `INSTALL_CHV_BRIDGE_IFACE` | `ens19` | Legacy uplink; ignored unless seeding is disabled |
| `INSTALL_CHV_PLAINTEXT_HTTP` | `0` | Explicit opt-out: `1` serves plain HTTP `:80` (logs a warning; removes `webui.env`; loses HSTS/Secure-cookie guarantees) |
| `INSTALL_CHV_TLS_CERT` / `INSTALL_CHV_TLS_KEY` | generated | Supply an existing edge certificate/key pair (validated; key must not be world-readable; never logged). Both must be set together. |

Optional supply-chain pins (full list: [installer reference](installer-reference.md)):

| Variable | Effect |
|---|---|
| `INSTALL_CHV_BASE_IMAGE_SHA256` | Expected sha256 of the Ubuntu noble image; without it the mutable image is fetched over TLS only |
| `CHV_RELEASE_GPG_PUBKEY` | ASCII-armored release key; when set, the tarball checksum signature is required and verified |
| `INSTALL_CHV_GPG_PUBKEY_FILE` | Path to the same key instead of inlining it |
| `INSTALL_CHV_TARBALL_PATH` | Install from a local release tarball instead of downloading |
| `INSTALL_CHV_TARBALL_SHA256` | Expected sha256 for that local tarball |

**Expected duration:** roughly 10–15 minutes on a fresh host and a fast
network. Most of it is downloads — the release tarball, Cloud Hypervisor and
`ch-remote`, the firmware, and the Ubuntu noble base image. The installer then
waits up to ~30 s for API health, up to 60 s for the node to reach
`TenantReady`, and up to 300 s for the seeded network's single-owner gateway
check.

A successful run ends with:

```
===============================================
  CHV All-in-One Installation Complete!
===============================================

Version:        <version>
Node ID:        <node-id>
Web UI:         https://<host-ip>/
API:            http://127.0.0.1:8080/
Database:       /var/lib/chv/controlplane.db
```

## 5. First login

Open `https://<host-ip>/` and log in as `admin`. The generated edge certificate
is signed by `/etc/chv/certs/ca.crt`; trust that CA (or supply your own
certificate/key) to avoid browser warnings. Read the bootstrap password on the
host (mode `0600`, root only):

```bash
sudo cat /etc/chv/initial_admin_password
```

You are forced to rotate it immediately. The file is **not** rewritten after
rotation; treat it as the bootstrap credential only.

**What `403 PASSWORD_CHANGE_REQUIRED` means.** The seeded admin's session
carries a `must_change_password` claim. Until you complete the rotation in the
UI, every protected API route answers `403` with
`"code": "PASSWORD_CHANGE_REQUIRED"`. This is the admin session claim, not the
one-time node-enrollment bootstrap token in `/etc/chv/bootstrap.token`.

## 6. Verify

Run as root. The authenticated checks use the **rotated** password (step 5).

```bash
systemctl status chv-controlplane chv-agent chv-stord chv-nwd nginx
curl -fsS http://127.0.0.1:8080/health

# Verify the default TLS edge without -k: HTTPS UI, HSTS, and :80 redirect.
curl -fsS --cacert /etc/chv/certs/ca.crt https://127.0.0.1/ >/dev/null
curl -sI --cacert /etc/chv/certs/ca.crt https://127.0.0.1/ | grep -i strict-transport-security
curl -sI http://127.0.0.1/ | grep -i '^location: https://'

# Rotate the bootstrap password in the UI first, then use the new password.
command -v jq >/dev/null || sudo apt-get install -y jq
read -rsp 'admin password: ' ADMIN_PW; echo
TOKEN=$(curl -fsS -X POST http://127.0.0.1:8080/api/v1/auth/login \
  -H 'Content-Type: application/json' \
  -d "$(jq -nc --arg u admin --arg p "$ADMIN_PW" '{username:$u,password:$p}')" \
  | jq -r .token)
curl -fsS -X POST http://127.0.0.1:8080/v1/nodes \
  -H "Authorization: Bearer ${TOKEN}" \
  -H 'Content-Type: application/json' -d '{}' | jq .
```

What good looks like: all five units active, `/health` returns a healthy JSON
body, HTTPS serves the UI with `Strict-Transport-Security`, `:80` returns a 301
to HTTPS, and the node list contains the local node with state `TenantReady`. The
API-only login returns a bearer token; the browser login sets a cookie and
never returns the JWT. If `/v1/nodes` still answers
`403 PASSWORD_CHANGE_REQUIRED`, the seeded admin's JWT carries
`must_change_password=true` until the UI rotation completes.

## 7. Confirm the seeded VM

Open **Virtual Machines** in the UI and select `dev-vm-1` (1 vCPU / 512 MB /
10 GB). The installer creates it with desired power state `Running`, so the
orchestrator starts it; the installer itself does not wait for the guest to
boot. Confirm the power state reaches **Running**; if the start is still in
flight, give the operation a few seconds to settle, and if it has not started,
press **Start** on the VM card.

Its serial console lives behind the `:443` HTTPS edge over `wss://`: the UI
opens `/ws/vms/<node-id>/<vm-id>/console`; nginx proxies it **unchanged** to
the BFF on `127.0.0.1:8080`, and the BFF bridges to the owning agent over the
existing management mTLS gRPC `:9443` (or the existing Unix socket) — **no new
node port**. User authentication and `require_vm_owner` authorize issuance; the
short-lived, single-use, node-scoped ticket is carried only in
`Sec-WebSocket-Protocol`, and the agent revalidates it together with its
mTLS/credential identity. Boot-log reads (`POST /v1/vms/console`) are
owner-authorized and bounded and read the owning node's `console.log` tail
through the agent, not a control-plane-local file. The managed relay stays
gated on hardened console-ticket signing keys plus node `console.rpc-v1`; the
default install does **not** generate or configure those keys, so manually
provision the CP-only Ed25519 private key on the control plane and the public
verification key on every agent (see
[OPERATIONS.md](../OPERATIONS.md#console-and-boot-log-ticket-signing-keys-1348))
before expecting console/boot-log to work. Until then, and on old agents,
requests return typed `CONSOLE_ROUTE_UNAVAILABLE` and never fall back to
`:8444`. `console_bind = "127.0.0.1:8444"` remains loopback-default and must
never be exposed; only existing management mTLS `:9443` may be reachable from
the control plane to nodes, restricted to the control-plane/management
network. Legacy `/etc/nginx/conf.d/chv-console-backends.conf` `$ws_backend`
map/direct mode is deprecated and requires explicit default-off
`console_legacy_direct_enabled = true` opt-in. To check the edge and the
legacy loopback agent console listener:

```bash
sudo nginx -T | grep -nE 'location ~ \^/ws/vms/|proxy_pass http://127.0.0.1:8080'
sudo ss -ltnp | grep ':8444\b'
```

## 8. Where things live

| Path | Contents |
|---|---|
| `/etc/chv/controlplane.toml`, `agent.toml`, `stord.toml`, `nwd.toml` | Daemon configuration |
| `/etc/chv/certs/` | Generated CA, server/agent client certificates, and edge certificate/key (`edge.crt` 0644, `edge.key` 0600) |
| `/etc/chv/webui.env` | Systemd env file pinning `CHV_COOKIE_SECURE=1` under TLS (removed by the explicit plaintext opt-out) |
| `/etc/chv/encryption.key` | Credential-encryption key (`0600`, owned by `chv`); `/etc/chv/encryption.env` points at it |
| `/etc/chv/bootstrap.token` | One-time node-enrollment token. The normal API seeding path leaves its expiry unset; the sqlite fallback sets one hour. Delete it after the node enrolls. |
| `/etc/chv/initial_admin_password` | Bootstrap admin password (`0600`, root) |
| `/var/lib/chv/controlplane.db` | Control-plane SQLite database |
| `/var/lib/chv/agent/` | Agent state, Core store, and per-VM runtime files |
| `/var/lib/chv/nwd/` | Network topologies, policies, exposures, DHCP state |
| `/opt/chv/ui/` | Web UI static assets served by the control plane |
| `/usr/local/share/chv/migrations/` | Database migrations |
| `/var/log/chv/` and journald | Service logs (`journalctl -u <unit>`) |
| `/etc/nginx/sites-available/chv` | The proxy-only TLS edge configuration (`:443` + `:80` redirect; installer-managed and rewritten on rerun) |
| `/etc/nginx/conf.d/chv-console-backends.conf` | Legacy/deprecated create-once `$ws_backend` direct-agent console map (not referenced by the managed site; preserved across installer reruns; default `127.0.0.1:8444`; map values are `IP:port` literals and keys are PCRE regexes over raw `$request_uri`; remove once no legacy mapping depends on it) |

Package installs use `/usr/share/chv/ui` and `/usr/share/chv/migrations`. See
the [installer reference](installer-reference.md) for the full flag and path map.

## 9. Upgrade and teardown

Package installs upgrade forward-only (`dpkg -i` plus `apt-get -f`, or
`dnf install ./…rpm` over the existing version); downgrade is unsupported. See [upgrade](upgrade.md) for the backup
checklist, restart order, and historical transition notes. The all-in-one
installer has no in-place upgrade: a plain re-run refuses to proceed while
persistent data exists, and `--wipe` is the destructive reset.

> **Warning:** `--wipe` destroys the control-plane database, `/etc/chv`
> (including certificates and node identity), the VMs, and the host network
> state. Back up anything you need first. See [uninstall](uninstall.md) for a
> path-by-path list of what is removed and preserved, and for the
> `quick-install.sh --uninstall [--purge]` path.

## 10. Troubleshooting

| Symptom | Check | Fix |
|---|---|---|
| Install exits: `Expected exactly one interface to own the default gateway 10.200.0.1` | `ip -4 addr show \| grep '10.200.0.1/'` | Find the other owner and remove that bridge or address. The installer already removes CHV's own legacy `chvbr0` and NAT state; `--wipe` is the reset for an expendable prior CHV install. See [uninstall](uninstall.md). |
| `/` returns 404, a blank page, or a TLS warning | `systemctl status chv-controlplane nginx`; `curl -sS --cacert /etc/chv/certs/ca.crt -o /dev/null -w '%{http_code}\n' https://127.0.0.1/`; `curl -sS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/` | If `:8080` serves the UI but the HTTPS edge does not, fix the edge/certificate: `sudo nginx -t && sudo systemctl restart nginx` (or use binary `[http_tls]` for basic WebUI/API only; browser and `chvctl` serial console and boot-log access require the installed proxy-only nginx TLS edge (#1345), and the edge alone does not enable or qualify the managed relay; nginx is optional only for basic WebUI/API, not for console/boot-log). If `:8080` also fails, inspect `journalctl -u chv-controlplane -n 100`; after replacing the UI tree restart the control plane so it recomputes the shell's CSP hashes. Trust `/etc/chv/certs/ca.crt` or supply `INSTALL_CHV_TLS_CERT`/`INSTALL_CHV_TLS_KEY`; never use `curl -k`. |
| Login page loads but API calls return 401/403 | `curl -sS -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:8080/api/v1/auth/login -H 'Content-Type: application/json' -d '{"username":"admin","password":"<password>"}'` | Complete the forced password rotation in the UI (step 5). `403 PASSWORD_CHANGE_REQUIRED` means the session predates the rotation. |
| Node never enrolls / node list is empty | `systemctl status chv-agent`, `ls -l /etc/chv/bootstrap.token`, `journalctl -u chv-agent -n 100` | Check that `:8443` is listening and the token is valid; see [Agent Fails to Enroll](../DEPLOYMENT.md#agent-fails-to-enroll). |
| A service fails to start with `Address already in use` | `ss -ltnp \| grep -E ':(80\|443\|8080\|8443\|8444\|9101\|9102\|9103\|9901)\b'` | Stop the conflicting service, then restart in the [documented order](upgrade.md#5-restart-in-order) (control plane, node daemons, agent, then nginx). |

More: the consolidated [troubleshooting guide](troubleshooting.md),
[`docs/DEPLOYMENT.md` § Operations & Troubleshooting](../DEPLOYMENT.md#operations--troubleshooting),
and [`docs/OPERATIONS.md` § Troubleshooting Quick Reference](../OPERATIONS.md#troubleshooting-quick-reference).

## Choosing `install.sh` vs `quick-install.sh`

| Property | `install.sh` (qualified) | `quick-install.sh` (lab) |
|---|---|---|
| UI served by | Control plane on loopback `:8080` behind nginx `:443` | Control plane binary directly on `0.0.0.0:443` (`[http_tls]`) |
| TLS | HTTPS edge on `:443` by default (`:80` 301 redirect, HSTS, `CHV_COOKIE_SECURE=1`); self-signed CHV CA with CHV-CA-signed edge cert or supplied cert/key | HTTPS listener on `:443` by default (HSTS, `CHV_COOKIE_SECURE=1`); generated CHV-CA-signed edge cert or supplied cert/key; explicit `INSTALL_CHV_PLAINTEXT_HTTP=1` opt-out to plain `:8080` |
| Console `/ws/` | Yes, nginx proxies unchanged to BFF → existing agent mTLS/UDS; managed relay gated on manually provisioned ticket signing keys + `console.rpc-v1` | Route exists on binary listener, but direct `[http_tls]` supports basic WebUI/API only; browser and `chvctl` serial console and boot-log access require the installed proxy-only nginx TLS edge (#1345). Managed relay stays default-off/unqualified; the edge does not enable or qualify it, and it remains gated on manually provisioned ticket signing keys + `console.rpc-v1` (installer does not generate or configure keys) |
| Admin seeded | Yes, forced rotation | Yes, forced rotation |
| Bootstrap token | Yes, one-time | Yes, one-time |
| Default network + test VM | Yes (`dev-vm-1`) | **No** |
| VMM | v53.0 pinned/replaced | v53.0 pinned/replaced |
| Version floor | Current artifact | v0.4.0 |
| Re-run | Refuses with data; `--wipe` | Upgrades in place; `--force` for foreign layouts |
| Tier | `[QUALIFIED — KVM-VERIFIED]` | `[CONTAINER-VERIFIED]` |

**Exposure warning:** the quick path serves basic WebUI/API over HTTPS on
`0.0.0.0:443` by default, with no nginx edge proxy. The same-origin BFF
`/ws/vms/...` route exists on the listener, but browser and `chvctl` serial
console and boot-log access require the installed proxy-only nginx TLS edge
(#1345); the managed console relay remains default-off and unqualified, is not
enabled or qualified by the edge, and stays gated on manually provisioned
hardened console-ticket signing keys plus node `console.rpc-v1` (the installer
does not generate or configure keys). `console_bind =
"127.0.0.1:8444"` remains loopback-only and must never be exposed; only the
existing management mTLS `:9443` may be reachable from the control plane to
nodes, restricted to the control-plane/management network. Only the explicit
`INSTALL_CHV_PLAINTEXT_HTTP=1` opt-out on a fresh install falls back to
plaintext `0.0.0.0:8080`; never expose that plaintext listener to untrusted
networks. Preserved configs from pre-D7 installs remain plaintext on rerun.
See
[installer reference § Mode differences](installer-reference.md#mode-differences).

The quick path is a single command too:

```bash
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh | sudo bash -s -- --version 0.4.0-rc.23
```

It is unpinned-safe only after `0.4.0` is stable; today the unpinned form
resolves `0.3.0` and fails closed (the script requires v0.4.0+). Its full
differences and limits are in
[installer reference § Mode differences](installer-reference.md#mode-differences).
