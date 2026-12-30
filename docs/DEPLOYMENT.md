# CHV Deployment Guide — All-in-One Host

This guide deploys CHV on a single Linux host. The host runs the **control plane** (orchestration, API, Web UI) and Cloud Hypervisor (the VMM) as the VM runtime.

> **Version:** see the [current release status](release/current-status.md) for
> the current stable and candidate tags, their qualification state, and the
> version to install today. `VERSION` holds the base version; release tags
> carry the `-rc.N` suffix.<br>
> **Target:** Ubuntu 24.04 LTS amd64 (qualified); Ubuntu 22.04 LTS amd64 is
> build-supported. Both need KVM, and the all-in-one installer is apt-based<br>
> **Database:** SQLite (no external database service required)

---

## Table of Contents

1. [Quick Start (One-Liner Install)](#quick-start-one-liner-install)
2. [Multi-Host Role Install (cluster-1.0 E01)](#multi-host-role-install-cluster-10-e01)
3. [Quick Install (single command, from GitHub releases)](#quick-install-single-command-from-github-releases)
4. [What Gets Installed](#what-gets-installed)
5. [Build & Package a Release](#build--package-a-release)
6. [Manual Deployment (Step-by-Step)](#manual-deployment-step-by-step)
7. [Multi-Node WebSocket Console Routing](#multi-node-websocket-console-routing)
8. [Serving the Web UI in package mode](#serving-the-web-ui-in-package-mode)
9. [Hosting the Installer (`get.cellhv.com`)](#hosting-the-installer-getcellhvcom)
10. [Operations & Troubleshooting](#operations--troubleshooting)

---

## Quick Start (One-Liner Install)

The qualified path for a fresh Ubuntu 24.04 amd64 host with `/dev/kvm` and root.
It installs the four CHV daemons (`chv-controlplane`, `chv-agent`,
`chv-stord`, `chv-nwd`), a proxy-only nginx TLS edge on `:443` with `:80`
redirecting to HTTPS, a self-signed CHV CA plus a CHV-CA-signed edge
certificate, HSTS, `CHV_COOKIE_SECURE=1` session cookies, a seeded `admin`
(forced password rotation), the default network, and a `dev-vm-1` VM (created
with desired state `Running`; the installer does not wait for guest boot).

Pin the current candidate until `0.4.0` is stable:

```bash
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh | sudo INSTALL_CHV_VERSION=0.4.0-rc.19 bash -s
```

Unpinned, the installer resolves the latest **stable** release, which is `0.3.0`
today. That release predates the binary-served WebUI and proxy-only nginx
shape, so an unpinned run installs the API and agents without the current
WebUI. The installer requires `bash` (`set -o pipefail`); do not replace
`bash -s` with `sh -`.

- Prerequisites, first login, verification, and the seeded VM:
  [install/quickstart.md](install/quickstart.md).
- Every flag, environment variable, and trust check:
  [install/installer-reference.md](install/installer-reference.md).
- Current stable/candidate and qualification state:
  [release/current-status.md](release/current-status.md).

**Disclosures:** x86_64/amd64 only. The installer pins Cloud Hypervisor and
`ch-remote` to v53.0; `INSTALL_CHV_ALLOW_VMM_MISMATCH=1` keeps host binaries
that differ, producing an **OFF-PIN and UNQUALIFIED** install. This quick
start is single host only: no multi-host, automatic HA/failover, tenant
backup/restore, or live migration. ADR-051/E14 active-passive control-plane
replication is design-only. The separate `--role=control-plane` / `--role=node` path below
writes the multi-host mTLS shape; it is unit/contract-tested but not part of
this all-in-one qualified lane.

### Network defaults

With seeding enabled (the default), `chv-nwd` owns the `10.200.0.1` gateway on
its own `br-<id>`; the installer keeps IPv4 forwarding and a subnet-wide NAT
rule and fails unless exactly one interface owns the gateway (rc.6 blocker B3).
`INSTALL_CHV_BRIDGE_IFACE` is used only for the legacy `INSTALL_CHV_NO_SEED=1`
bridge path. For the seeded CIDR and legacy bridge overrides, use the tables in
[install/quickstart.md § Install](install/quickstart.md#4-install); the full
variable list is in
[install/installer-reference.md](install/installer-reference.md#installsh-environment-variables).

### What the installer does

1. Installs system dependencies (`nginx`, `qemu-kvm`, `bridge-utils`, `iptables`, etc.)
2. Downloads and installs CHV binaries, Web UI assets, and database migrations
3. Downloads and installs the pinned Cloud Hypervisor v53.0 and `ch-remote`
4. Generates a self-signed CHV TLS CA, service certificates, and a CHV-CA-signed
   edge certificate at `/etc/chv/certs/edge.{crt,key}` (or validates and copies
   operator-supplied `INSTALL_CHV_TLS_CERT`/`INSTALL_CHV_TLS_KEY`), and pins
   `CHV_COOKIE_SECURE=1` in `/etc/chv/webui.env`
5. Writes `controlplane.toml`, `agent.toml`, `stord.toml`, and `nwd.toml`
6. Creates a one-time bootstrap token at `/etc/chv/bootstrap.token`
7. Installs systemd services for the four CHV daemons
8. Configures nginx as a proxy-only TLS edge on `:443` (the control plane
   serves the static UI on loopback `127.0.0.1:8080`); `:80` redirects to HTTPS
   with 301 and HSTS is emitted on HTTPS responses
9. Starts the services and enrolls the local agent
10. Creates the default network through the API, so `chv-nwd` is the single owner of `10.200.0.1/24`, and seeds `dev-vm-1`

When the run completes (the services settle within about a minute), open
`https://<host-ip>/` and log in as `admin` with the password in
`/etc/chv/initial_admin_password` (mode 0600, root-owned, printed once).
The edge certificate is signed by the generated CHV CA at
`/etc/chv/certs/ca.crt`; browsers will warn until that CA is trusted or you
supply an operator certificate. Rotation is forced on first login; protected
API routes return `403 PASSWORD_CHANGE_REQUIRED` until you rotate.

Plaintext HTTP is an explicit opt-out for fresh installs:
`INSTALL_CHV_PLAINTEXT_HTTP=1` logs a warning and serves `:80` without TLS
(HSTS and Secure-cookie guarantees are lost, and `/etc/chv/webui.env` is
removed). Use `INSTALL_CHV_TLS_CERT` and `INSTALL_CHV_TLS_KEY` together to
supply an existing certificate/key instead of the generated CHV-CA-signed
pair.

**Release artifact and trust:** the remote tarball's `.sha256` sidecar is
always required and verified. Set `CHV_RELEASE_GPG_PUBKEY` or
`INSTALL_CHV_GPG_PUBKEY_FILE` to require a detached signature over that
sidecar; without a key the install is checksum-only and explicitly unsigned.
Local tarballs verify only `INSTALL_CHV_TARBALL_SHA256`; local directories
have no authenticity check. See
[install/installer-reference.md](install/installer-reference.md) and
[Verify Release Artifacts](release/verify-release-artifacts.md).

---

## Multi-Host Role Install (cluster-1.0 E01)

The primary path for a control plane that dispatches to remote node agents over
mTLS. It is separate from the all-in-one quick start above, which stays
unchanged. The credential model, trust directions, enrollment sequence, and
failure modes are in [`runbooks/multi-host-pki.md`](runbooks/multi-host-pki.md);
this section is the host-level install order.

Topology used by the first test environment: **control plane on one host,
agents on the others**. The control-plane host does not have to be a member of
the agent set; the example below uses `192.168.122.12` as the CP and
`192.168.122.11`/`.13` as nodes.

### 1. Control plane

The role tooling ships in `v0.4.0-rc.19+` release tarballs under `scripts/`.
Run from a repository checkout or the extracted tarball (the installer path
differs by layout; the role flags do not):

```bash
# repository checkout
INSTALL=./scripts/install.sh
# extracted v0.4.0-rc.19+ tarball
INSTALL=./install.sh

sudo "$INSTALL" --role=control-plane \
  --control-plane-address 192.168.122.12 \
  --control-plane-dns chv-cp.lab
```

This installs only `chv-controlplane`, the Web UI, and migrations; generates
the multi-host trust-domain PKI in `/etc/chv/pki` (node CA, CP server CA, CP
client CA, and ADR-056 migration CA) on a fresh host (later runs reuse it and
only add a missing legacy migration CA without rotating existing CAs), writes
`controlplane.toml` with
`deployment.topology = "multi-host"`, the `[tls]` node CA,
`[agent_transport] mode = "tcp"` plus `[agent_transport.tls]`, and the
`[migration]` migration CA paths; applies the
database migrations; seeds the `admin` user exactly as the all-in-one path does;
and leaves the control plane healthy. It also writes the shared
`/etc/chv/jwt.secret` (`root:chv 0640`) that nodes use for the remaining
shared keys (such as `console_jwt` and the legacy single-host compatibility
`agent_auth_token`). Per-node control-plane → agent credentials are not
configured in this file: the control plane mints them automatically at
enrollment/rotation, stores them encrypted in `node_agent_credentials`, and the
agent persists its own in the mode-0600 identity-generation file
`node-credential.json`. It does not install Cloud Hypervisor, base images, or a
default network.

The role host also gets the default D7 TLS edge: nginx on `:443` (`:80`
redirects to HTTPS, HSTS is emitted, and `CHV_COOKIE_SECURE=1` is written to
`/etc/chv/webui.env`). Its generated edge certificate
(`/etc/chv/certs/edge.crt`) is signed by the multi-host control-plane server
CA `/etc/chv/pki/cp-server-ca.crt`, **not** by the single-host all-in-one CA
`/etc/chv/certs/ca.crt`. Browsers and `curl` verifying
`https://<control-plane>/` should trust `/etc/chv/pki/cp-server-ca.crt` (or
trust the issuer of an operator-supplied `INSTALL_CHV_TLS_CERT`/
`INSTALL_CHV_TLS_KEY` pair) and must not use `-k`; the completion banner
prints the applicable trust CA. The same `cp-server-ca.crt` is the node's
`--control-plane-ca-cert` trust anchor. `INSTALL_CHV_PLAINTEXT_HTTP=1` is the
explicit logged plaintext opt-out on fresh role installs.

The role install also seeds the serial-console routing map at
`/etc/nginx/conf.d/chv-console-backends.conf`. It is created only when absent,
so installer reruns preserve operator mappings. Its default routes every
`/ws/vms/...` path to the local loopback agent at `127.0.0.1:8444`; that
default is inert on a control-plane-only host because no local agent runs
there. For multi-host console routing, add one `node_id` -> console-backend
mapping per node using an `IP:port` literal (see
[Multi-Node WebSocket Console Routing](#multi-node-websocket-console-routing))
and keep the agent console port restricted to the control-plane/management
network, never public (ADR-029). The node role currently keeps its
`console_bind` on loopback by default; cross-host loopback relay to the
controller is tracked separately in #1348.

The generated `controlplane.toml` also carries the public enrollment config:
`[node_enrollment]` with `public_url =
"https://<cp>:8443"` for gRPC enrollment, `installer_base_url` for the HTTPS
edge serving `/install-node.sh`, and the public `cp_server_ca_cert_path` /
`cp_client_ca_cert_path` (the node CA public cert is read from
`[tls].ca_cert_path`). If those public files/URL are absent, the control plane
still starts and online enrollment reports capability unavailable with an
explicit reason; adding a host never rewrites existing config, services, nginx,
or cluster state.

### 2. Add a node with online enrollment (recommended)

Two online paths exist and require no control-plane restart or database edit:

- **WebUI Add host (admin-only):** open `/nodes` and click **Add host** (the
  capability must be ready). Enter a strict node id, an optional display name,
  and the node's canonical unicast management IP, then confirm. The modal
  downloads a one-time `chv-join-<node-id>.chvjoin` bundle containing the
  short-lived bootstrap-class certificate/key, one-time invitation token, and
  public CP/node CA trust anchors. On the fresh node, run the shipped helper
  via the release installer:

  ```bash
  sudo ./install.sh --role=node --join-bundle /root/chv-join-<node-id>.chvjoin
  ```

  The bundle is mode `0600`, sensitive one-time material; delete it after
  enrollment. The preflight refuses an existing CHV install, active services,
  persistent workload/database state, or non-empty role artifacts before
  changing the host. The role install does not install a control plane, does
  not write `jwt.secret`, and starts only `chv-stord`, `chv-nwd`, `chv-agent`;
  the node's serial console remains explicitly unavailable until per-node
  console trust exists (ADR-029 §6.1).

- **CLI join token + one-liner:** on the control-plane host (admin bearer
  session), run:

  ```bash
  chvctl node join-token create --label rack-a --ttl 30m --max-uses 1 \
    [--intended-node-id <node-id>]
  chvctl node join-token list
  chvctl node join-token revoke <token-id>
  ```

  The create response prints the token once and a one-liner that prompts for
  the token (`read -rsp`), verifies CP TLS with a pinned CA fingerprint and
  verifies the `/install-node.sh` checksum before any host change. The token
  is enrollment-only (`chv_jtok_…`), stored as SHA-256 at rest, bounded to
  1 h TTL and `max_uses <= 1000`, revocable, and never embedded in the command
  line or URL. The fresh node runs the one-liner; the helper generates
  keypairs locally, submits CSRs over a CP-TLS-verified connection to
  `JoinNode`, receives managed node-client/node-server certificates plus the
  one-time per-node credential, and stages the identity generation before
  starting services. Invitations and join tokens are authenticated/audited;
  enrollment attempts are rate-limited per source IP and admin mutations per
  actor.

The legacy offline bootstrap-token procedure below remains supported for
manual/air-gapped use, but it is no longer required for a fresh multi-host
node. Multi-host operation remains **unqualified** (see ADR-029/030); this
workflow does not change qualification status.

### 2a. Legacy manual: mint one bootstrap credential and token per node

On the control-plane host:

```bash
sudo scripts/mint-node-bootstrap.sh /etc/chv/pki 192-168-122-11 /root/node1-bootstrap
```

The wrapper calls `gen-node-bootstrap-cert.sh` (the node CA key never leaves
this host), writes `bootstrap.token` `0600`, and prints the exact
`bootstrap_tokens` insert. Insert it with the control plane stopped, as in
[§10](#10-bootstrap-token); a live SQLite write can leave a WAL sidecar the
service cannot open. The token is single-use.

### 3. Node

Copy to the node: `cp-server-ca.crt`, `cp-client-ca.crt`,
`bootstrap-<node-id>.crt`, `bootstrap-<node-id>.key`, `bootstrap.token`, and
`jwt.secret`. Then:

```bash
# repository checkout
INSTALL=./scripts/install.sh
# extracted v0.4.0-rc.19+ tarball
INSTALL=./install.sh

sudo "$INSTALL" --role=node \
  --control-plane-url https://192.168.122.12:8443 \
  --node-id 192-168-122-11 \
  --advertise-addr 192.168.122.11 \
  --bootstrap-token-file /root/node1-bootstrap/bootstrap.token \
  --bootstrap-cert /root/node1-bootstrap/bootstrap-192-168-122-11.crt \
  --bootstrap-key  /root/node1-bootstrap/bootstrap-192-168-122-11.key \
  --control-plane-ca-cert /root/node1-bootstrap/cp-server-ca.crt \
  --client-ca-cert /root/node1-bootstrap/cp-client-ca.crt \
  --jwt-secret-file /root/node1-bootstrap/jwt.secret
```

This installs the `chv-node` payload only (`chv-agent`, `chv-stord`, `chv-nwd`,
Cloud Hypervisor, and firmware), writes the multi-host `agent.toml` with
`[agent.grpc]`, installs the bootstrap pair `crt 0644` / `key 0640 root:chv`,
and starts the node units. Enrollment is agent-driven; there is no
`enroll-node` command. Verify from the control plane:

```bash
chvctl node list    # status must be TenantReady before placement
```

The role path refuses an unknown role, missing role inputs, a node without a
bootstrap credential/token, and mixing a role with all-in-one-only flags. It
validates and stages every input (and the release) before stopping a service:
a role re-run refuses to proceed while CHV VMs are running, or when persistent
node data is present, unless `--wipe` is explicit. A control-plane re-run
preserves the database and the shared `jwt.secret`; pass
`--rotate-jwt-secret` to replace the secret deliberately. It does **not** mint
certificates on the node. An existing PKI is reused, and a missing/stale
control-plane leaf is reissued from the existing CAs without rotating the node
CA; an incomplete CA set fails closed instead. A node install on a host that
still carries control-plane/all-in-one private keys refuses until the operator
passes `--confirm-clean-pki` (delete them) or `--wipe`. Installed PKI keys are
`0640 root:chv` so the `chv` service can read them.

Role inputs are validated and staged before `--wipe` removes anything. Node
certificates, key, CA files, and token source are copied into a root-only
`0700` directory under `/run` and the staged copies are validated; the JWT
source is read into memory and length-checked in the same pre-wipe pass. A
missing, unreadable, empty, or malformed input aborts before any service stop
or state removal. This validation runs before the installer's dependency step,
so `openssl` must already be present on the node. A `--wipe` node rebuild
without `--jwt-secret-file` or `CHV_JWT_SECRET` reuses the existing
`/etc/chv/jwt.secret` before the wipe deletes it and prints a warning; pass the
control plane's current secret explicitly instead of relying on the deployment
being destroyed. On the control plane, a short `CHV_JWT_SECRET` and
`--rotate-jwt-secret` without a candidate are likewise rejected before
`--wipe`; PKI generation still happens after the wipe.

> **Evidence boundary.** The role path is covered by offline contract tests plus
> tarball assembly checks. `v0.4.0-rc.19+` tarballs ship the
> three helper scripts under `scripts/`, so no repository checkout is required.
> A package-installed 3-node lane is still required before claiming multi-host
> qualification; see
> [`plans/epics/cluster-1.0/E01-multi-host-transport.md`](plans/epics/cluster-1.0/E01-multi-host-transport.md).

---

## Quick Install (single command, from GitHub releases)

A lab path for a fresh Linux host. It prefers `.deb`/`.rpm` packages and falls
back to the release tarball; the control plane serves the WebUI itself over
HTTPS on `0.0.0.0:443` via `[http_tls]` (D7 default, with a CHV-CA-signed edge
certificate, HSTS, and `CHV_COOKIE_SECURE=1` in `/etc/chv/webui.env`), with
**no nginx**. It seeds the admin and bootstrap token but no default network,
base image, or test VM, and the `/ws/` serial console does not work on the
binary-served path. Fresh installs can explicitly opt out to plaintext
`:8080` with `INSTALL_CHV_PLAINTEXT_HTTP=1` (logged warning); existing
configs are preserved on rerun, so a pre-D7 plaintext config stays plaintext.
Tier: `[CONTAINER-VERIFIED]`; `scripts/install.sh` above remains the qualified
path.

Pin the current candidate until `0.4.0` is stable:

```bash
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh | sudo bash -s -- --version 0.4.0-rc.19
```

The unpinned command resolves `0.3.0` and fails closed because the script
requires v0.4.0+. A dry run of the pinned candidate changes nothing on the
host:

```bash
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh | sudo bash -s -- --version 0.4.0-rc.19 --dry-run
```

The installer also provisions the pinned Cloud Hypervisor edk2 UEFI firmware
(`ch-97eeb7b09`, x86_64 `CLOUDHV.fd`) at `/var/lib/chv/hypervisor-fw`, verifying
size and SHA-256 and replacing a legacy artifact; see
[install/installer-reference.md](install/installer-reference.md#trust-and-verification).

See [install/quickstart.md](install/quickstart.md) for the mode comparison and
[install/installer-reference.md](install/installer-reference.md) for flags,
uninstall/purge, and the 0.4.0 floor.

---

## What Gets Installed

### Processes on the Host

```
┌─────────────────────────────────────────────────────────────┐
│                      Combined Host                          │
│  ┌─────────────────┐  ┌─────────────────────────────────┐   │
│  │  chv-controlplane│  │        chv-agent               │   │
│  │  gRPC :8443      │◄─┤  enrolls to control plane      │   │
│  │  HTTP :8080      │  │  manages chv-stord / chv-nwd   │   │
│  │  SQLite DB       │  │  launches cloud-hypervisor VMs │   │
│  └─────────────────┘  └─────────────────────────────────┘   │
│           ▲                        │                        │
│           │                        ├─► chv-stord (daemon)   │
│           │                        └─► chv-nwd   (daemon)   │
│  nginx :443 TLS + :80→https redirect (binary serves UI)     │
│  ┌─────────────────────────────────────────────────────┐    │
│  │  br-<id> (10.200.0.1/24) ─NAT─► uplink ──► internet │    │
│  │  (chv-nwd owns the seeded default network)          │    │
│  └─────────────────────────────────────────────────────┘    │
└─────────────────────────────────────────────────────────────┘
```

### Key Files & Directories

| Path | Purpose |
|------|---------|
| `/usr/bin/chv-*` | CHV binaries |
| `/usr/bin/cloud-hypervisor` | Cloud Hypervisor VMM |
| `/etc/chv/controlplane.toml` | Control plane config |
| `/etc/chv/agent.toml` | Agent config |
| `/etc/chv/stord.toml` | Storage daemon config |
| `/etc/chv/nwd.toml` | Network daemon config (socket, runtime dir; bridges are API-created from the network id via `chv_common::bridge_name_for_network`) |
| `/etc/chv/certs/` | TLS CA and certificates (including edge.crt/edge.key on the TLS edge) |
| `/etc/chv/webui.env` | Optional systemd env file pinning `CHV_COOKIE_SECURE=1` under TLS (root-owned) |
| `/var/lib/chv/controlplane.db` | SQLite database |
| `/var/lib/chv/cache/` | Agent durable cache |
| `/var/lib/chv/storage/localdisk/` | Local disk storage pool |
| `/opt/chv/ui/` | Web UI static files |
| `/usr/local/share/chv/migrations/` | Database migration files |

### Default Ports

| Port | Service | Bound To |
|------|---------|----------|
| 8443 | gRPC (control plane ↔ agent) | `127.0.0.1` |
| 8444 | Agent serial-console WebSocket + authenticated boot-log HTTP (`/vms/{vm_id}/console-log`; nginx `/ws/` proxy target and BFF boot-log upstream) | `127.0.0.1` (local default via `console_bind`; multi-host nodes must bind a management-reachable address/port) |
| 8080 | HTTP admin API (+ Web UI when `[webui]` is enabled); loopback behind nginx, or explicit plaintext opt-out on quick-install | `127.0.0.1` (install.sh) / `0.0.0.0` (quick-install plaintext opt-out) |
| 443 | Default HTTPS edge: nginx TLS (install.sh) or binary `[http_tls]` (quick-install/packages) | `0.0.0.0` |
| 80 | nginx plaintext redirect to `https://` (install.sh TLS default) | `0.0.0.0` |
| 9103 | Control-plane metrics (`metrics_bind`) | `127.0.0.1` |
| 9901 | Agent metrics (optional) | `127.0.0.1` |
| 9101 | Storage daemon metrics (`metrics_bind`) | `127.0.0.1` |
| 9102 | Network daemon metrics (`metrics_bind`) | `127.0.0.1` |

The agent console listener on `:8444` is plain HTTP/WS; the UI edge's TLS
protects browser-to-edge traffic only. The BFF itself calls each owning
node's console listener to fetch boot logs (`GET /vms/{vm_id}/console-log`)
using a short-lived read-only single-use `chv:console-log` JWT in the
`Authorization: Bearer` header. In multi-host deployments each remote node
must set `agent.toml` `console_bind` to a management-reachable address/port
(the default remains `127.0.0.1:8444` pending #1348), a non-default console
port must be encoded in `agent_ws_address` because the advertise/grpc
fallbacks assume 8444, the BFF/control plane must be able to reach each
node's console listener over the trusted management network, and firewall
rules must restrict that port to the management network (never expose it to
untrusted networks). Multi-host installer and nginx defaults are tracked in
#1348 and #1347.

The metrics listeners are unauthenticated and loopback by default; Prometheus
scrapes them without an admin JWT. See
[docs/OBSERVABILITY.md](OBSERVABILITY.md) for the auth model and remote-scrape
guidance.

The bind is **fatal when the port is already in use** (a typo must not leave a
daemon silently unscrapable). The packaged install runs one stord and one nwd
per host, so the defaults above are unambiguous. A host that runs **more than
one instance of the same daemon** (test harnesses, side-by-side migrations, or
a future multi-pool split) must give every instance its own `metrics_bind`;
reusing the default fails the second instance at startup with `Address already
in use`. The qualification harness sets explicit values for exactly this
reason; `127.0.0.1:0` asks the kernel for an ephemeral port when the listener
is not scraped (#659).

### Verification

```bash
# Check services
systemctl status chv-controlplane
systemctl status chv-agent
systemctl status chv-stord
systemctl status chv-nwd
systemctl status nginx

# Health endpoint
curl http://127.0.0.1:8080/health

# The seeded admin must rotate its password on first login. Do that in the UI
# (https://<host>/) first; then use the new password for the API checks below.
# Verify the HTTPS edge with the generated CHV CA (never -k):
curl -fsS --cacert /etc/chv/certs/ca.crt https://127.0.0.1/ >/dev/null
curl -sI http://127.0.0.1/ | grep -i '^location: https://'
# The API-only login returns a bearer token; the browser login sets a cookie
# instead and never returns the JWT. jq is used to build/parse JSON.
command -v jq >/dev/null || sudo apt-get install -y jq
read -rsp 'admin password: ' ADMIN_PW; echo
TOKEN=$(curl -fsS -X POST http://127.0.0.1:8080/api/v1/auth/login \
  -H "Content-Type: application/json" \
  -d "$(jq -nc --arg u admin --arg p "$ADMIN_PW" '{username:$u,password:$p}')" \
  | jq -r .token)

# List nodes (should show the local host after enrollment)
curl -fsS -X POST http://127.0.0.1:8080/v1/nodes \
  -H "Authorization: Bearer ${TOKEN}" \
  -H "Content-Type: application/json" -d '{}' | jq .

# Logs
journalctl -u chv-controlplane -f
journalctl -u chv-agent -f
```

---

## Build & Package a Release

If you are developing CHV or want to host your own installer, use the build script in this repository.

### Prerequisites
- Rust toolchain (`rustup`)
- Node.js 22.17+ and `npm`
- Ubuntu/Debian build host

### Build the Release Tarball

```bash
# From the repository root
./scripts/build-release.sh
```

This will:
1. Build all Rust binaries in release mode
2. Build the SvelteKit Web UI
3. Assemble a release directory with binaries, UI, migrations, configs, and the installer
4. Create `dist/chv-<VERSION>-linux-amd64.tar.gz`
5. Generate a SHA256 checksum

### Install from a Local Build (Dev/Test)

```bash
# Build, uninstall previous version, and reinstall in one step
sudo ./scripts/dev-install.sh

# First-time install (skip uninstall step)
sudo ./scripts/dev-install.sh --no-uninstall

# Override network defaults
sudo INSTALL_CHV_BRIDGE_IFACE=eth0 ./scripts/dev-install.sh
```

Or manually:

```bash
./scripts/build-release.sh
sudo INSTALL_CHV_TARBALL_PATH=dist/chv-<version>-linux-amd64.tar.gz ./scripts/install.sh
```

---

## Manual Deployment (Step-by-Step)

If you prefer to deploy manually or need to customize every step, follow the detailed guide below.

### 1. Prerequisites

#### Hardware
- x86_64 server with **hardware virtualization** (VT-x / AMD-V)
- Minimum 4 cores, 8 GB RAM, 50 GB disk (unevidenced recommendation — see caveat below)

> These minimums are an unevidenced documentation guideline, not a
> qualification-backed envelope. The qualified deployment host was 16 vCPU
> with 31 GiB RAM; no scale claims are derivable from it.

#### Software
```bash
sudo apt update
sudo apt install -y \
  build-essential curl git pkg-config libssl-dev \
  nginx qemu-kvm bridge-utils iproute2 iptables

# Verify KVM
ls /dev/kvm
```

#### Cloud Hypervisor
```bash
CHV_VERSION="53.0"
CHV_SHA256="448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc"
curl -fsSL "https://github.com/cloud-hypervisor/cloud-hypervisor/releases/download/v${CHV_VERSION}/cloud-hypervisor-static" \
  -o /usr/local/bin/cloud-hypervisor
echo "${CHV_SHA256}  /usr/local/bin/cloud-hypervisor" | sha256sum -c -
chmod +x /usr/local/bin/cloud-hypervisor
ln -sf /usr/local/bin/cloud-hypervisor /usr/bin/cloud-hypervisor
cloud-hypervisor --version
```

### 2. Build from Source

```bash
# Rust
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source $HOME/.cargo/env

# Node.js (setup_22.x installs the latest 22.x release; CHV requires >= 22.17)
curl -fsSL https://deb.nodesource.com/setup_22.x | sudo -E bash -
sudo apt install -y nodejs

# Build binaries
cargo build --workspace --release

# Build UI
cd ui && npm install && npm run build
```

### 3. Host Preparation

```bash
sudo useradd --system --no-create-home --shell /usr/sbin/nologin chv
sudo usermod -aG kvm chv

sudo mkdir -p /etc/chv/certs
sudo mkdir -p /var/lib/chv/{cache,images,storage/localdisk}
sudo mkdir -p /var/log/chv
sudo mkdir -p /run/chv/{controlplane,agent,stord,nwd}
sudo mkdir -p /opt/chv/ui
sudo mkdir -p /usr/local/share/chv/migrations

sudo chown -R chv:chv /var/lib/chv /var/log/chv /run/chv
sudo chmod 750 /var/lib/chv /var/log/chv
```

### 4. Install Binaries & Assets

```bash
sudo install -m 755 target/release/chv-controlplane /usr/local/bin/
sudo install -m 755 target/release/chv-agent        /usr/local/bin/
sudo install -m 755 target/release/chv-stord        /usr/local/bin/
sudo install -m 755 target/release/chv-nwd          /usr/local/bin/

sudo cp -r ui/build/* /opt/chv/ui/
sudo chown -R www-data:www-data /opt/chv/ui

sudo cp -r cmd/chv-controlplane/migrations/* /usr/local/share/chv/migrations/
sudo chown -R chv:chv /usr/local/share/chv/migrations
```

### 5. Bridge and NAT Network Setup

The qualified installer leaves the seeded `default` network to `chv-nwd`: it
creates `br-<id>` and assigns `10.200.0.1/24`, and the installer configures
forwarding plus NAT. Creating a second bridge with the same address routes
guest traffic to the dead device (rc.6 blocker B3), so do not also create
`chvbr0` when the default network is seeded.

If you are installing without the default network (`INSTALL_CHV_NO_SEED=1`),
the legacy bridge bootstrap is:

```bash
BRIDGE_NAME="chvbr0"
BRIDGE_CIDR="10.200.0.1/24"
BRIDGE_NET="10.200.0.0/24"
UPSTREAM_IFACE="ens19"

# Create bridge
ip link add name $BRIDGE_NAME type bridge
ip link set $BRIDGE_NAME up
ip addr add $BRIDGE_CIDR dev $BRIDGE_NAME

# Attach upstream interface
ip link set $UPSTREAM_IFACE master $BRIDGE_NAME
ip link set $UPSTREAM_IFACE up

# Enable IP forwarding and NAT
sysctl -w net.ipv4.ip_forward=1
echo "net.ipv4.ip_forward=1" | sudo tee /etc/sysctl.d/99-chv-forward.conf

iptables -t nat -A POSTROUTING -s $BRIDGE_NET ! -d $BRIDGE_NET -j MASQUERADE

# Persist iptables
sudo iptables-save | sudo tee /etc/iptables/rules.v4
```

### 6. TLS Setup

```bash
sudo openssl genrsa -out /etc/chv/certs/ca.key 4096
sudo openssl req -x509 -new -nodes -key /etc/chv/certs/ca.key \
  -sha256 -days 3650 -out /etc/chv/certs/ca.crt \
  -subj "/O=CHV/CN=chv-ca"

sudo chmod 640 /etc/chv/certs/ca.key
sudo chmod 644 /etc/chv/certs/ca.crt
sudo chown root:chv /etc/chv/certs/ca.key /etc/chv/certs/ca.crt
```

The edge certificate/key (`/etc/chv/certs/edge.crt`, `/etc/chv/certs/edge.key`)
can be minted by `scripts/install.sh` (CHV-CA-signed with localhost,
127.0.0.1, hostname, and local-IP SANs) or supplied through
`INSTALL_CHV_TLS_CERT`/`INSTALL_CHV_TLS_KEY` (validated for readable regular
files, matching cert/key, parseable unexpired PEM, and a root-only key; never
logged/copied into logs). Manual deployments must provision these paths before
starting the nginx/toml TLS configuration. To have the binary itself serve
HTTPS/WSS, add an `[http_tls]` table with `server_cert_path` and
`server_key_path`; when `[webui]` is enabled (or on fresh quick-install), TLS
on `0.0.0.0:443` is the default and HSTS is emitted. Do not enable
`[http_tls]` behind the nginx edge, which already terminates TLS and holds
the control plane on plaintext loopback `127.0.0.1:8080`.

### 7. Configuration

**`/etc/chv/controlplane.toml`**
```toml
grpc_bind = "127.0.0.1:8443"
http_bind = "127.0.0.1:8080"
# Dedicated Prometheus listener (unauthenticated, loopback). The legacy
# /metrics route on http_bind stays admin-gated; scrapers use this instead.
metrics_bind = "127.0.0.1:9103"
log_level = "info"
runtime_dir = "/run/chv/controlplane"
# Legacy migration master. Per-purpose keys below are derived from this
# value when they are not configured explicitly.
jwt_secret = "<generate with: openssl rand -base64 32>"

# Per-purpose secrets (#662): >=32 chars each and distinct from one another.
# user_jwt signs end-user sessions; console_jwt signs serial-console JWTs;
# agent_auth_token is the LEGACY shared control-plane → agent bearer token.
# Since #1054 the control plane instead mints a per-node credential at
# enrollment and rotates it atomically with the node certificate; new/multi-host
# dispatch sends only that per-node credential. agent_auth_token is retained
# for single-host compatibility with nodes/agents that have no per-node
# credential yet, so keep it configured/matching during upgrades. Rotating a
# single node's credential does not require changing this shared value: rotate
# the node certificate or re-enroll the node.
[secrets]
user_jwt = "<generate with: openssl rand -hex 32>"
console_jwt = "<generate once; use the SAME value in agent.toml>"
agent_auth_token = "<generate once; use the SAME value in every served agent.toml>"
# credential_encryption = "<optional explicit key; overrides credential_encryption_file>"
# credential_encryption_file = "/etc/chv/encryption.key"  # preferred; 64 hex, mode 0600

[security]
# Fail-closed default. The local-dev bypass is refused while this is true.
production = true

[database]
url = "sqlite:///var/lib/chv/controlplane.db"
migrations_dir = "/usr/local/share/chv/migrations"
max_connections = 4
min_connections = 1
acquire_timeout_secs = 5

[tls]
ca_cert_path = "/etc/chv/certs/ca.crt"
ca_key_path = "/etc/chv/certs/ca.key"

# The control plane binary serves the built UI itself (#447). nginx is not
# required for basic WebUI/API access; the example nginx edge is proxy-only
# and is used for the /ws/ serial-console proxy.
[webui]
enabled = true
dir = "/opt/chv/ui"
```

**`/etc/chv/agent.toml`**
```toml
socket_path = "/run/chv/agent/api.sock"
runtime_dir = "/var/lib/chv/agent"
log_level = "info"
control_plane_addr = "https://127.0.0.1:8443"
stord_socket = "/run/chv/stord/api.sock"
nwd_socket = "/run/chv/nwd/api.sock"
chv_binary_path = "/usr/bin/cloud-hypervisor"
stord_binary_path = "/usr/local/bin/chv-stord"
nwd_binary_path = "/usr/local/bin/chv-nwd"
cache_path = "/var/lib/chv/cache/agent-cache.json"
# Single durable lifecycle authority (prompt-02 cutover): core-managed runs
# CellHV Core as the sole authority on this node — the qualified default.
# "legacy" is a compatibility adapter only (explicit opt-in).
authority_mode = "core-managed"
node_id = ""
metrics_bind = "127.0.0.1:9901"
bootstrap_token_path = "/etc/chv/bootstrap.token"
tls_cert_path = "/run/chv/agent/agent.crt"
tls_key_path = "/run/chv/agent/agent.key"
ca_cert_path = "/etc/chv/certs/ca.crt"
# Control-plane TLS server trust anchor (ADR-029 §3): the control-plane
# server CA, never the node CA. Required for multi-host; optional for
# single-host where it falls back to the enrolled/bootstrap CA.
# control_plane_ca_cert_path = "/etc/chv/tls/control-plane-server-ca.crt"

# Per-purpose secrets (#662). These MUST match the control plane's values.
# On a single-host upgrade you may omit [secrets] entirely: both sides
# derive the same keys from a matching legacy jwt_secret. Configure them
# explicitly to rotate a purpose independently. agent_auth_token is the
# LEGACY shared bearer token, used only as single-host compatibility when this
# agent has no persisted per-node credential. Once an agent has adopted a
# per-node credential it requires it and rejects legacy-only requests; the
# legacy token is never a downgrade path. The per-node credential issued at
# enrollment is persisted automatically as node-credential.json (0600) in the
# identity generation; multi-host refuses startup without it.
[secrets]
console_jwt = "<same as controlplane.toml [secrets] console_jwt>"
agent_auth_token = "<same as controlplane.toml [secrets] agent_auth_token>"

[migration]
# ADR-056: unicast IPv4 the Cloud Hypervisor migration receiver binds and
# reports. Must be inside the CP's exclusive [migration] network_cidr and
# differ from management addresses; changing it requires migration identity
# rotation (re-enroll/rotate the node). Absent/outside refuses tcp: migration.
# advertise_address = "10.44.0.11"

[security]
# Fail-closed default. On the agent, allow_insecure_agent_auth is a
# local-development bypass and is refused while production = true. On the
# control plane this key only relaxes config validation; it never changes
# the token sent to agents.
production = true
# Agent-only: Unix UIDs allowed to connect to the agent socket. Empty means
# the agent's own effective UID. The control plane ignores this key.
# agent_auth_allowed_peer_uids = []

# Stord respawn config fidelity (#385): point the supervisor at the
# operator's stord.toml so a respawned stord keeps every operator key
# (runtime_dir, backend_type, device_allowlist, [migration]) instead of
# a minimal generated config. Omitted = historical generated respawn.
stord_config_path = "/etc/chv/stord.toml"

# nwd respawn config fidelity (#504): same pass-through for the network
# daemon — point the supervisor at the operator's nwd.toml so a
# respawned nwd keeps every operator key (the [overlay], [ebpf] and
# [fabric] blocks) instead of a minimal generated config. Omitted =
# historical generated respawn.
nwd_config_path = "/etc/chv/nwd.toml"

# Guest-liveness (boot) watchdog — OPT-IN, disabled when omitted.
# Detects a guest frozen mid-boot (the cloud-hypervisor serial-manager
# defect, present at both the former v43.0 pin and the current v53.0 pin
# — #448 campaign leg 02: the console stalls with no boot-complete
# marker while vm.info keeps reporting Running) and recovers it with a
# bounded vm.reboot.
# Only enable this on nodes whose guest images print the marker:
# a marker-based detector cannot distinguish a frozen boot from a quiet
# marker-less guest, nor from an adopted guest whose console wrapped
# past its banner (all bounded by max_reboots).
# The stall window is progress-based, not rate-based: any console byte
# resets it. A console crawling through a v53.0 pre-connect backlog
# (CH #8322 — after a late attach, the boot marker can arrive well over
# a minute behind the backlog head) is waited out; only a console that
# goes genuinely silent for stall_secs fires.
[watchdog]
enabled = false
boot_marker = "systemd-logind"  # printed by every systemd boot
stall_secs = 120                # no console bytes for this long = stalled
max_reboots = 2                 # per unhealthy episode, then stand down
healthy_reset_secs = 900        # sustained health resets the budget
```

`[agent.grpc]` (the multi-host TCP listener) is not part of a single-host
install; see [`runbooks/multi-host-pki.md`](runbooks/multi-host-pki.md) §4. The
listener always serves the managed node-server identity issued at enrollment.
`cert_path` and `key_path` are deprecated: the agent refuses to start when
either is set, because an operator-supplied pair cannot be rotated or revoked by
the control plane. Enrollment publishes the issued client/server/CA set and the per-node agent
credential (`node-credential.json`, mode `0600`, schema 1) as a complete
validated generation under `{runtime_dir}/identity/` and commits it by
atomically replacing `identity/current`; a fresh enrollment therefore supersedes
any older generation (which is retained only as `identity/previous`). An older
pre-generation flat layout is read only as a last-resort fallback and is never
written. A failed rotation before the commit leaves the previous generation
live; a committed rotation is authoritative even if the cache save fails (the
next startup repairs the cache from the pointer), and startup falls back from
`current` to `previous`/the newest valid generation. A durable
`identity/.enrollment-in-progress` marker plus a self-describing
`enrollment.json` inside the generation let startup finish an interrupted
enrollment without consuming a second bootstrap token; a reset for re-enrollment
must remove the whole identity directory, not just the cache, so a leftover
markerless generation is never adopted.

The single-host control-plane → agent hop is a local Unix-domain socket
(`0600`), not mTLS. Since #1054 (ADR-029 §6.2), each RPC carries a per-node
credential bound to the target node id and audience `chv:agent:<node_id>`
(`x-chv-node-credential-*` metadata). The control plane resolves the active
credential from encrypted storage before connecting/reusing a pooled channel;
the agent compares id, secret, node, audience, and epoch in constant time
before any handler runs and also verifies the connecting UID via `SO_PEERCRED`.
Missing, stale, revoked, wrong-node, wrong-audience, malformed, or
undecryptable credentials are rejected with `UNAUTHENTICATED` (fail-closed);
rejections are logged at `warn`, rate-limited to one per 60 seconds with a
suppressed count, and credential material is never logged. Rotation replaces
the credential in the same commit as the node certificates and evicts only that
node's pooled channel; revocation retires that node's active credential without
affecting other nodes. A node with no per-node credential (pre-#1054 upgrade)
may still use the legacy shared `x-chv-agent-token` on the single-host path
only; an agent with a configured per-node credential never accepts the legacy
header, and multi-host never sends it. On the agent,
`allow_insecure_agent_auth = true` is accepted only with
`production = false`, logs a loud warning, and is for local development only; the agent
also requires a `dev`-feature build (`cargo build --features dev`) or it
refuses to start with the bypass enabled. On the control plane the same key
only relaxes config validation. `agent_auth_allowed_peer_uids` is an
agent-only setting. Rotation, revocation, and migration from the legacy shared
`jwt_secret` are documented in
[`runbooks/agent-auth-and-secret-rotation.md`](runbooks/agent-auth-and-secret-rotation.md).

**`/etc/chv/nwd.toml`**
```toml
socket_path = "/run/chv/nwd/api.sock"
runtime_dir = "/run/chv/nwd"
log_level = "info"
# Dedicated Prometheus listener; loopback default is 127.0.0.1:9102.
metrics_bind = "127.0.0.1:9102"

# Bridge topology (bridge name, CIDR, upstream interface) is configured at
# runtime via gRPC topology specs from the control plane, not in this file.
```

**`/etc/chv/stord.toml`**
```toml
socket_path = "/run/chv/stord/api.sock"
runtime_dir = "/var/lib/chv/storage/localdisk"
log_level = "info"
# Dedicated Prometheus listener; loopback default is 127.0.0.1:9101.
metrics_bind = "127.0.0.1:9101"
```

### 8. Credential Encryption Key

The control plane encrypts S3 backup credentials, NetBox API tokens, and
per-node control-plane → agent credentials (`node_agent_credentials`) at rest
with AES-256-GCM. The preferred key source is a dedicated file,
`/etc/chv/encryption.key` (exactly 64 hex characters, mode `0600`, owned by
the service user). Resolution order is: `[secrets] credential_encryption`
(explicit key) > `[secrets] credential_encryption_file` >
`CHV_ENCRYPTION_KEY_FILE` > `CHV_ENCRYPTION_KEY` (deprecated). Generate the
key once and **back it up with the database**: ciphertext can only be read
with the key that wrote it, and there is no online re-encryption.

```bash
sudo sh -c 'umask 077; printf "%s\n" "$(openssl rand -hex 32)" > /etc/chv/encryption.key'
sudo chown chv:chv /etc/chv/encryption.key
sudo chmod 0600 /etc/chv/encryption.key
sudo sh -c 'umask 077; printf "CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key\n" > /etc/chv/encryption.env'
sudo chmod 0600 /etc/chv/encryption.env
```

`chv-controlplane.service` loads the env shim via `EnvironmentFile`; the shim
contains only the key-file path. If no usable key is configured (no explicit
config key/file, no `CHV_ENCRYPTION_KEY_FILE`, and `CHV_ENCRYPTION_KEY` unset
or empty), the control plane logs a warning at startup and **rejects
credential writes** (fail-closed): S3 backup and NetBox credentials are never
stored in plaintext, and enrollment/certificate rotation fail closed **before
consuming a bootstrap token or minting certificates** because the new per-node
agent credential is encrypted first. The `CHV_JWT_SECRET` fallback was removed
(#336): a host that previously encrypted under the JWT signing secret must set
the key file to that old secret value to keep existing ciphertexts readable, or
re-enter/reissue the credentials.

**Fail-closed dispatch.** Every control-plane → agent dispatch resolves and
decrypts the target node's active per-node credential before dialing or reusing
a pooled channel. Missing, wrong, or corrupted key material, a tampered
ciphertext, a revoked/missing active credential for a node with credential
history, or a node/audience mismatch fails the dispatch closed (no request is
sent, `NODE_CREDENTIAL_*` or an internal fail-closed error is surfaced). It
never falls back to the shared `agent_auth_token` for a node that has
credential history, even on the single-host path. Only a single-host node that
has never had a per-node credential (pre-#1054 compatibility) may still use the
legacy shared token.

**Key loss, key change, and recovery.** Treat the key as part of the database
backup. A database restored without the matching key cannot read stored S3 or
NetBox credentials, and its active per-node agent credentials are undecryptable
until reissued. The current manual recovery procedure is in the
[Control Plane DR runbook](runbooks/control-plane-dr.md); ADR-051/E14 verified
recovery bundles (DB + key + CA/CP certificates + cluster identity) are
design-only and not implemented. The exact recovery paths are:

- **Original key available:** restore `/etc/chv/encryption.key` together with
  the database (0600, owned by the service user), restart `chv-controlplane`,
  and confirm a node dispatch uses its active credential again. Do not mix keys
  across hosts or backups.
- **Key lost or deliberately rotated:** install a usable key (mint a new one
  with the command above) and restart `chv-controlplane`. S3/NetBox ciphertext
  written under the old key reads as missing/unrecoverable and must be
  re-entered (guest-backup S3 re-entry remains blocked by the backup fence; see
  OPERATIONS.md). For each node, the old active per-node credential cannot be
  decrypted, so dispatch fails closed until a fresh credential is issued under
  the active key: trigger that node's certificate rotation
  (`RotateNodeCertificate`, normally automatic every 12 h) or re-enroll it
  with a fresh one-time bootstrap token. Rotation is preferred: it mints and
  commits a fresh node/audience-bound credential atomically with the rotated
  certificates, revokes the previous active row (`revoked_reason = "rotated"`),
  returns the new secret once to the agent, and the agent publishes it in the
  new identity generation and switches its live auth state immediately.
  Re-enrollment does the same while replacing the node identity. Repeat for
  every affected node, and confirm each node has a current active epoch:
  ```bash
  sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
    "SELECT credential_id, epoch, issued_at, revoked_at, revoked_reason
       FROM node_agent_credentials WHERE node_id = '<NODE_ID>' ORDER BY epoch;"
  ```
  Old rows stay revoked/undecryptable metadata under the retired key. Do not
  delete rows to force legacy fallback and do not copy `node-credential.json`
  between nodes or generations.
- **Key changed back after partial recovery:** a node reissued under the newer
  key is active under that newer key. Either keep the key that wrote each
  active credential or reissue under the final key; a mismatched key always
  fails closed rather than downgrading.

On the agent, `node-credential.json` must be a regular mode-`0600` file owned
by the agent's effective UID at exactly
`{runtime_dir}/identity/<generation>/node-credential.json` (symlinked path
components are rejected). A recorded credential whose file is missing,
unreadable, or invalid fails startup, enrollment finalization, and rotation
closed; once a node has adopted a per-node credential it is never downgraded
back to legacy-compatible state. If refreshing the live auth state after a
rotation fails, the agent fails closed (retiring both the old credential and
the legacy token) and exits for supervisor restart. See
OPERATIONS.md "Credential encryption key" and
[`runbooks/agent-auth-and-secret-rotation.md`](runbooks/agent-auth-and-secret-rotation.md)
§5–6 for backup, loss, reissue, and rotation procedures.

### 9. systemd Services

```bash
sudo cp docs/examples/systemd/chv-controlplane.service /usr/lib/systemd/system/
sudo cp docs/examples/systemd/chv-agent.service        /usr/lib/systemd/system/
sudo cp docs/examples/systemd/chv-stord.service        /usr/lib/systemd/system/
sudo cp docs/examples/systemd/chv-nwd.service          /usr/lib/systemd/system/
# The hardened chv-nwd unit needs /run/netns to exist (root:chv 0770).
# The .deb ships this as a tmpfiles entry; on the tarball/manual path install
# the same entry so it is recreated on every boot, then apply it now:
sudo cp packaging/tmpfiles/chv-node.conf /usr/lib/tmpfiles.d/chv-node.conf
sudo systemd-tmpfiles --create /usr/lib/tmpfiles.d/chv-node.conf
sudo systemctl daemon-reload
```

The files under `/usr/lib/systemd/system` are vendor-owned. Do not edit them in
place: both package upgrades and tarball installs replace those files. Put
local changes in a drop-in instead:

```bash
sudo systemctl edit chv-agent
# Add only the overridden settings, for example:
# [Service]
# Environment=CHV_LOG_LEVEL=debug
```

Avoid creating a full `/etc/systemd/system/chv-*.service` copy. A full unit in
`/etc` has higher precedence than the vendor unit, so it keeps shadowing vendor
fixes even after a successful upgrade. The installers remove only pristine
historical copies; a modified full-unit override is preserved and reported so
an administrator can migrate its local settings to a drop-in. Inspect the
effective unit and its drop-ins with `systemctl cat chv-agent`.

Service startup order:
- `chv-controlplane` — starts first (runs migrations, opens SQLite DB)
- `chv-stord` and `chv-nwd` — start independently
- `chv-agent` — starts after all three above are up; enrolls with the control plane

### 10. Bootstrap Token

`--role=node` consumes `/etc/chv/bootstrap.token`; `--role=control-plane`
prints the supported mint/insert commands. For a manual multi-host install,
`scripts/mint-node-bootstrap.sh` wraps both halves (credential + token + insert)
and is preferred over the hand-written sequence below.

```bash
BOOTSTRAP_TOKEN=$(openssl rand -hex 32)
printf '%s' "$BOOTSTRAP_TOKEN" | sudo tee /etc/chv/bootstrap.token
sudo chmod 640 /etc/chv/bootstrap.token
sudo chown root:chv /etc/chv/bootstrap.token

# Insert token hash into SQLite database (manual writes to the live database
# are unsafe; see OPERATIONS.md "Live Database Access"). On a fresh host the
# database does not exist yet: start the control plane, wait for /health so
# migrations finish, then stop it before the offline insert.
sudo systemctl start chv-controlplane
curl --retry 30 --retry-delay 1 --retry-connrefused -fsS \
  http://127.0.0.1:8080/health >/dev/null
sudo systemctl stop chv-controlplane
TOKEN_HASH=$(printf '%s' "$BOOTSTRAP_TOKEN" | sha256sum | awk '{print $1}')
EXPIRES=$(date -u -d "+1 hour" '+%Y-%m-%dT%H:%M:%SZ')
sudo runuser -u chv -- sqlite3 /var/lib/chv/controlplane.db \
  "INSERT OR IGNORE INTO bootstrap_tokens
   (token_hash, description, one_time_use, expires_at, created_at)
   VALUES ('${TOKEN_HASH}', 'Manual deploy', 1,
           '${EXPIRES}', strftime('%Y-%m-%dT%H:%M:%SZ','now'));"
sudo chown chv:chv /var/lib/chv/controlplane.db /var/lib/chv/controlplane.db-wal /var/lib/chv/controlplane.db-shm 2>/dev/null || true
sudo systemctl start chv-controlplane
```

### 11. Web UI edge (binary TLS or nginx)

The control plane binary serves the built UI because `[webui] enabled = true`
is set in `/etc/chv/controlplane.toml` above. Basic WebUI/API access does
**not** require nginx: you can terminate TLS in the binary with `[http_tls]`
and `http_bind = "0.0.0.0:443"` (see
[Serving the Web UI in package mode](#serving-the-web-ui-in-package-mode)),
or use the proxy-only nginx example below. nginx is needed only for the
`/ws/` serial-console proxy, which the binary does not implement (#447).

```bash
# Provide /etc/chv/certs/edge.crt (0644) and /etc/chv/certs/edge.key (0600)
# before reloading nginx; the example terminates HTTPS on :443 by default and
# redirects :80 to HTTPS with 301 + HSTS. It proxies the UI/API to the
# control plane binary on 127.0.0.1:8080 and routes /ws/ to the agent; it
# serves no static files and sets no Content-Security-Policy header (the
# binary emits the per-build hash-bearing CSP).
printf 'CHV_COOKIE_SECURE=1\n' | sudo tee /etc/chv/webui.env >/dev/null
sudo chmod 0600 /etc/chv/webui.env && sudo chown root:root /etc/chv/webui.env
sudo cp docs/examples/nginx/chv-ui.conf /etc/nginx/sites-available/chv
sudo ln -sf /etc/nginx/sites-available/chv /etc/nginx/sites-enabled/chv
sudo rm -f /etc/nginx/sites-enabled/default
sudo nginx -t
sudo systemctl restart nginx
```

Do not add a static `root`/`try_files` or a hard-coded
`Content-Security-Policy` override to nginx: the binary owns UI serving and
computes the inline-bootstrap script hashes for the served `index.html`.
After replacing the UI tree on disk, restart `chv-controlplane` so it
recomputes those hashes.

For multi-node serial-console routing with this manual example, edit the
inline `map $request_uri $ws_backend` block in
`/etc/nginx/sites-available/chv` (copied from
`docs/examples/nginx/chv-ui.conf`). On a `scripts/install.sh` host, the site
file is installer-managed and rewritten on reruns; edit the create-once
`/etc/nginx/conf.d/chv-console-backends.conf` drop-in instead. See
[Multi-Node WebSocket Console Routing](#multi-node-websocket-console-routing).

### 12. Start Services

```bash
sudo systemctl enable --now chv-controlplane
sudo systemctl enable --now chv-stord
sudo systemctl enable --now chv-nwd
sudo systemctl enable --now chv-agent
```

---

## Multi-Node WebSocket Console Routing

> **Deployment status:** Multi-node operation is code-supported but unqualified.
> Control-plane dispatch resolves a local Unix-socket path, so
> control-plane-driven operations cannot reach a remote node. The qualified
> topology is single-host. Default multi-host installer/nginx templates are
> tracked separately in #1348 (installer) and #1347 (nginx); remote console
> proxy and boot-log retrieval require reachable node console endpoints and a
> per-node nginx mapping.

When CHV runs on multiple hypervisor nodes, VM serial consoles must be routed to the correct node.  There are two deployment modes.

### Direct Mode

Each node has its `agent_ws_address` column set in the `nodes` table (e.g. `192.168.1.10:8444`).  The backend-for-frontend (BFF) returns a full `ws://` or `wss://` URL and the browser connects directly to the node agent.  This is the simplest setup, but it requires the browser to reach every node on the network. Explicit `http`/`ws` schemes normalize to `ws://` and `https`/`wss` to `wss://` (standard default ports 80/443 when no port is given); scheme-less addresses use the request TLS state and default to port 8444 when no port is present, with paths stripped.

```bash
# Set a node's WebSocket address (stop the control plane first — manual
# writes to the live database are unsafe; see OPERATIONS.md
# "Live Database Access")
sudo systemctl stop chv-controlplane
sqlite3 /var/lib/chv/controlplane.db \
  "UPDATE nodes SET agent_ws_address = '192.168.1.10:8444' WHERE node_id = 'node-1';"
sudo systemctl start chv-controlplane
```

### Proxied Mode (Default)

When `agent_ws_address` is empty (or the client passes `?proxied=true`), the BFF returns a relative path that includes the `node_id`:

```
/ws/vms/{node_id}/{vm_id}/console
```

The short-lived console ticket is **not** in the URL. The UI passes it as
the WebSocket subprotocol (`new WebSocket(url, [ticket])`), which travels in
the `Sec-WebSocket-Protocol` request header (#660) and therefore never lands
in access logs, proxy logs, or browser history. nginx forwards that header
by default; no special configuration is required.

nginx strips the `/ws/vms/{node_id}` prefix and forwards the request to the correct agent backend using a static `map`.  This works when nodes are on private networks or the UI is behind a firewall. The default installer/nginx templates only map the local agent; per-node mappings are an operator step until #1347/#1348 land.

#### Configuring nginx for Multi-Node

Both the installer and the example configurations use the same routed console
contract: nginx matches `/ws/vms/{node_id}/...`, rewrites the path to
`/vms/{vm_id}/console` (preserving query arguments), and proxies to the
backend selected by `map $request_uri $ws_backend`.

Where the map lives depends on how nginx was installed:

- **`scripts/install.sh` hosts (all-in-one and control-plane roles):** the site
  file `/etc/nginx/sites-available/chv` is installer-managed and rewritten on
  every run. Do not put node mappings there. Edit the drop-in
  `/etc/nginx/conf.d/chv-console-backends.conf` instead. The installer creates
  it only when absent, with a single-host default of `127.0.0.1:8444`, and
  never overwrites it on rerun, so operator mappings survive installer
  reruns. The drop-in is included in nginx's `http` context (on
  Debian/Ubuntu `conf.d` is loaded before `sites-enabled`) and must contain
  exactly one `map $request_uri $ws_backend` block.
- **Package/example hosts (`/usr/share/chv/examples/chv-example.conf` or
  `docs/examples/nginx/chv-ui.conf`):** these standalone examples keep the
  `map $request_uri $ws_backend` block inline near the top of the same file.
  Edit that block, and do not also define a second `map $request_uri
  $ws_backend` in another included file (for example the installer drop-in).

1. Find the `node_id` for each compute node:

   ```bash
   sudo runuser -u chv -- sqlite3 /var/lib/chv/controlplane.db \
     "SELECT node_id, agent_ws_address FROM nodes;"
   ```

2. Edit the map in the file appropriate for your install and add one line per
   compute node:

   ```nginx
   map $request_uri $ws_backend {
       default              127.0.0.1:8444;
       ~^/ws/vms/node-1/   192.168.1.10:8444;
       ~^/ws/vms/node-2/   192.168.1.11:8444;
       ~^/ws/vms/node\.3/  192.168.1.12:8444;
   }
   ```

   The `node_id` value must match the `node_id` stored in the CHV database.
   Map values **must be `IP:port` literals** for the node's agent console
   endpoint reachable from the nginx host: `proxy_pass http://$ws_backend`
   has no nginx `resolver` configured, so a hostname value fails at request
   time with 502 `no resolver defined`.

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
   through to `default`. Do not rely on the default backend as a security
   boundary; restrict agent console ports with a firewall regardless.

3. Test and reload nginx:

   ```bash
   sudo nginx -t
   sudo systemctl reload nginx
   ```

#### Control-plane-only multi-host hosts

A `--role=control-plane` install runs the nginx edge and creates
`/etc/nginx/conf.d/chv-console-backends.conf` with the default loopback map,
but no local agent listens on `127.0.0.1:8444`, so the default is inert until
you add per-node entries. Map each enrolled `node_id` to that node's console
endpoint reachable from the control-plane/edge host. The `--role=node`
installer currently keeps the agent console bound to loopback by default; this
routing change does not bind a new interface, expose new ports, or implement
cross-host loopback relay (tracked separately in #1348). Do not work around
that by exposing the console port publicly.

#### Security Considerations

- The example terminates TLS in nginx on `:443` by default, emits HSTS, and sets `X-Forwarded-Proto: https` so the BFF generates `wss://` URLs for direct mode.
- In proxied mode, the WebSocket inherits nginx's TLS termination automatically because the browser connects to the same `wss://` origin. The short-lived console ticket travels in `Sec-WebSocket-Protocol` (#660), not the URL.
- Per [ADR-029](specs/adr/029-multi-host-dispatch.md), in this nginx-proxied topology the nginx edge is the only browser-facing surface (basic WebUI/API can also use the binary's `[http_tls]`). Agent consoles are token-gated and **must never be public**; on multi-host the console belongs on a management address with access restricted to the trusted network.
- Restrict the agent console port (`8444` by default) with a host firewall or network policy so only the nginx/control-plane host (or trusted management network) can reach it. Do not bind wildcard or expose `:8444` to untrusted networks, even in direct mode. The agent console listener is plain HTTP/WS for both the console WebSocket and the BFF boot-log HTTP fetch; it has no built-in TLS. TLS/WSS must be terminated by an external proxy or load balancer in front of the plain listener, and edge TLS protects only browser-to-edge (or proxy-to-agent) traffic. Firewall TCP/8444 to the trusted management network and do **not** expose agent console ports directly to untrusted networks; direct exposure of `:8444` is unsupported.
- The nginx map routes traffic; it does not add TLS, authentication, or port isolation to the agent console listener. Cross-host loopback console relay to the controller is a separate security/design question tracked in #1348.

#### Scaling Note

The static `map` approach is production-standard for small-to-medium clusters (tens of nodes).  For very large clusters, consider OpenResty with `lua-resty-upstream` or a dedicated gateway (Envoy, Traefik) that can route dynamically based on path or query parameters.

### Remote Boot Logs (BFF → Owning Agent)

The BFF fetches boot logs for `POST /v1/vms/console` directly from the owning
node's agent console listener:

- Request: `GET <http-or-https-origin>/vms/{vm_id}/console-log` with
  `Authorization: Bearer <token>`.
- Token: HS256 JWT with `sub = vm_id` and
  `aud = "chv:console-log"`, 60-second TTL, domain-separated from the
  interactive `chv:console` WebSocket ticket. The agent rejects interactive
  tickets on the log endpoint (and log tokens on the WebSocket) and enforces
  single-use replay rejection. Token validation allows a small 5-second
  clock-skew leeway and validates `nbf` when present.
- Response: bounded tail of `console.log` (at most 256 KiB raw / 500 lines);
  the BFF reads the JSON body with a 2 MiB cap (covering worst-case JSON
  escaping) and parses it once complete.
- Endpoint resolution: the BFF tries `agent_ws_address`, then
  `agent_advertise_addr`, then `agent_grpc_address`, using the first parseable
  usable endpoint and skipping blank or unparseable values, with paths
  stripped. Explicit `http`/`ws` schemes normalize to HTTP on port 80
  when no port is given; `https`/`wss` to HTTPS on port 443 when no port is
  given (explicit `https` origins are supported); scheme-less addresses
  default to the agent console port 8444. Direct console URLs normalize
  `http`→`ws` and `https`→`wss` (explicit `ws`/`wss` are preserved) and use
  the same port rules.
- Routing/errors: a removed owning node returns typed
  `503 CONSOLE_ROUTE_UNAVAILABLE` and never reads a local file. Absent or
  deleted VMs return `404` for admins and for the VM owner (tombstone
  behavior); `require_vm_owner` runs first, so a non-admin non-owner receives
  `403` even when the VM is absent or deleted. If at least one endpoint
  column is nonblank but none resolve to a usable console URL, or a `tcp` (or
  otherwise non-`unix`) node has no parseable endpoint, the BFF fails closed
  with typed `503 CONSOLE_ROUTE_UNAVAILABLE` rather than reading a stale local
  file; all owning-agent transport/HTTP/JSON/size failures map to the same
  typed 503. Legacy VMs with no owning node and live `agent_transport = 'unix'`
  nodes with all endpoint columns blank use the BFF-local runtime directory
  fallback.

Prerequisites for remote boot logs:

- The control-plane/BFF host must be able to reach each node's console
  listener. The listener is plain HTTP/WS (TLS must be terminated by an
  external proxy/LB in front of it), so restrict the console port to the
  trusted management network.
- Each remote node must configure `agent.toml` `console_bind` to a
  management-reachable address/port (for example `<mgmt-ip>:8444`). The
  default remains `127.0.0.1:8444` pending #1348, so a remote node using the
  default is unreachable from the BFF.
- If a node uses a non-default console port, encode it explicitly in
  `agent_ws_address` (for example `ws://10.0.0.5:9444` or `10.0.0.5:9444`):
  the `agent_advertise_addr` / `agent_grpc_address` fallbacks assume port
  8444, and an explicit scheme without a port uses 80/443.
- Default multi-host installer/nginx wiring and per-node nginx mappings remain
  tracked in #1348 (installer) and #1347 (nginx); these are operator steps
  until those land.

---

## Serving the Web UI in package mode

> **Deployment status:** [CONTAINER-VERIFIED]. The packaged serving
> shape — `[webui] enabled` behind the packaged proxy-only example
> edge, from the `.deb` layout — is exercised end to end by the
> container package-smoke leg (`scripts/package/smoke-webui.sh`, wired
> into `package-pr.yml`; #549, passed 2026-10-08; updated for the D7 TLS
> default and #1345's CSP/browser login-page render assertions). The
> operator still owns the edge configuration/certificate material, and
> guest-level UI behavior is a separate surface (#355).
> `scripts/install.sh` remains the qualified deployment path.

The `chv-controlplane` package ships the Web UI static tree at
`/usr/share/chv/ui`, and the control plane can serve it directly from
its own listener (`http_bind`, `127.0.0.1:8080` by default) — decision
D3 target, issue #447. Serving is **opt-in and disabled by default**
(fail-closed): no static assets are served unless the operator enables
the `[webui]` section. On the binary-served path the D7 default is TLS:
configure `[http_tls]` with `/etc/chv/certs/edge.crt` and
`/etc/chv/certs/edge.key`, bind `http_bind = "0.0.0.0:443"`, and set
`CHV_COOKIE_SECURE=1` (for example in `/etc/chv/webui.env`); the binary
then serves HTTPS/WSS (including `/v1/*` and `/api/*`) and emits HSTS.
The package also ships an example proxy-only nginx configuration at
`/usr/share/chv/examples/chv-example.conf` for operators who want an
nginx edge (HTTPS `:443` + `:80` 301 redirect + HSTS + gzip + the `/ws/`
console `wss://` proxy). Basic WebUI/API access does **not** require nginx;
the nginx edge is needed only for the `/ws/` serial console. The example is
TLS-by-default; serving plaintext requires an explicit replacement
configuration. It serves no static files and must not add a CSP header
override — the binary emits the per-build hash-bearing CSP for the UI shell.

### Prerequisites

1. Provision the control plane first. Provide the TLS CA and
   certificates, a real `jwt_secret`, and the admin user. The control
   plane fails closed without them. See
   [PACKAGING.md](PACKAGING.md) "Post-Install Steps".
2. Start the CHV services and verify the loopback listeners: the BFF
   on `127.0.0.1:8080`, the agent serial console on `127.0.0.1:8444`.
   Do not expose either listener directly; an nginx edge or the binary's
   `[http_tls]` listener is the supported front door.

### Steps

1. Enable the Web UI in `/etc/chv/controlplane.toml`:

   ```toml
   [webui]
   enabled = true
   # dir = "/usr/share/chv/ui"   # the package default
   ```

2. Restart the control plane and verify it serves the UI shell:

   ```bash
   sudo systemctl restart chv-controlplane
   curl -s http://127.0.0.1:8080/ | head
   ```

3. Edge or binary TLS:
   - **nginx edge (recommended for the `/ws/` console proxy):** provision
     `/etc/chv/certs/edge.crt` (0644) and `/etc/chv/certs/edge.key` (0600),
     then install the example proxy-only configuration. It terminates HTTPS
     on `:443`, redirects `:80` to HTTPS with 301, emits HSTS, and proxies
     `/ws/vms/{node_id}/…` over `wss://`. Set `CHV_COOKIE_SECURE=1` in
     `/etc/chv/webui.env` for the control-plane service.

     ```bash
     sudo cp /usr/share/chv/examples/chv-example.conf \
          /etc/nginx/sites-available/chv
     sudo ln -sf /etc/nginx/sites-available/chv /etc/nginx/sites-enabled/chv
     sudo rm -f /etc/nginx/sites-enabled/default
     sudo nginx -t
     sudo systemctl enable --now nginx
     ```
   - **Binary-served TLS (no nginx):** add `[http_tls]` with
     `server_cert_path = "/etc/chv/certs/edge.crt"` and
     `server_key_path = "/etc/chv/certs/edge.key"`, set
     `http_bind = "0.0.0.0:443"`, and pin `CHV_COOKIE_SECURE=1` in
     `/etc/chv/webui.env`. This is the quick-install default shape; the
     `/ws/` serial console remains unavailable without an edge (documented
     #447 boundary).

### What the binary serves (and what it does not)

- Request paths outside the reserved API prefixes (`/v1`, `/api`,
  `/admin`, `/health*`, `/ready`, `/internal`, `/metrics`) are served
  from `dir`; unmatched ones fall back to `index.html` (the SPA
  fallback, `try_files $uri $uri/ /index.html`). Reserved prefixes
  keep the JSON 404 — an API miss stays machine-readable.
- Cache posture mirrors the previous nginx edge: HTML shell routes
  (`/`, `/index.html`, percent-encoded equivalents, nested directory
  indexes, any `text/html` fallback response, and their conditional `304`
  responses) are served `no-cache, no-store, must-revalidate`;
  `/_app/immutable/` (SvelteKit's content-hashed assets) is served
  `public, max-age=31536000, immutable`; other assets carry no
  `Cache-Control`.
- The router's security headers (CSP, `x-content-type-options`,
  `x-frame-options`, `referrer-policy`) apply to served assets. The UI
  shell's CSP authorizes SvelteKit's inline bootstrap scripts with the exact
  SHA-256 hashes computed from `index.html` once when the control plane
  starts; `script-src` does not use `'unsafe-inline'`. The same hash-bearing
  CSP applies to shell routes (`/`, `/index.html`, percent-encoded
  equivalents, nested directory indexes, any `text/html` fallback response,
  and conditional `304` responses for those HTML routes); non-HTML asset
  `304`s keep the base CSP. The installed UI tree is treated as immutable
  until a control-plane restart, so replacing `index.html` on disk requires
  restarting the service to recompute the hashes and pick up the new asset
  filenames. API and health responses carry the base CSP without UI script
  hashes.
- Static assets are unauthenticated (the login page must load before
  login); every API route keeps its existing auth and CSRF posture.

### Serial console requires the `/ws/` proxy

In proxied mode the BFF returns console URLs of the form
`/ws/vms/{node_id}/{vm_id}/console`. The short-lived ticket is delivered
separately and carried in the `Sec-WebSocket-Protocol` header (#660), not
the query string. These URLs work only through an edge that proxies `/ws/`
through the `$ws_backend` map to the node's agent console listener (default
single-host backend `127.0.0.1:8444`): **the control plane binary does not
proxy `/ws/`** (the #447 decision — documented, not implemented;
maintainer-ratified 2026-10-07; see the issue). The example configuration
includes this proxy and map. Do not remove them; the VM serial console stops
working without them. For multi-node mappings see
[Multi-Node WebSocket Console Routing](#multi-node-websocket-console-routing).

Remote boot logs use a separate BFF → owning-agent HTTP call to
`/vms/{vm_id}/console-log` on each node's console listener with a short-lived
single-use read-only `chv:console-log` bearer token. The BFF reads the JSON
body with a 2 MiB cap, and invalid or non-`unix` addressless endpoints fail
closed with `503 CONSOLE_ROUTE_UNAVAILABLE` instead of reading a local file.
Each remote node must set `console_bind` to a management-reachable
address/port (default remains `127.0.0.1:8444` pending #1348), and a
non-default console port must be encoded in `agent_ws_address` because the
advertise/grpc fallbacks assume 8444. The BFF/control plane must be able to
reach each node's console listener over the trusted management network; the
listener is plain HTTP/WS (external TLS/WSS termination only), so restrict
that port to the management network. The packaged example and default
installer map only the local agent; multi-node nginx mappings are
operator-configured until #1347/#1348, and those issues also track default
multi-host installer support.

Basic WebUI/API access has a supported nginx-free path through the binary's
`[http_tls]` listener. For the serial console without an edge, the existing
option is [Direct Mode](#direct-mode) (`agent_ws_address` configured, browser
connects to the node agent directly); it is legacy/opt-in, exposes the node's
console listener to the browser network, and that listener is plain HTTP/WS,
so remote use needs a TLS-terminating proxy and a firewall-restricted
management path. A controller-side relay over the existing control-plane →
agent mTLS channel (no new node port exposure) is analyzed in #1348 and is
not implemented here.

### Notes

- D7 is resolved: TLS is the default on both the nginx edge and the
  binary-served `[http_tls]` path; plaintext is an explicit opt-out. See
  [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §8 D7.
- The example configuration mirrors the routed console contract written by
  `scripts/install.sh` (both are proxy-only TLS edges since #447; the binary
  owns static serving and the hash-bearing CSP; both route
  `/ws/vms/{node_id}/...` through `map $request_uri $ws_backend` and
  `proxy_pass http://$ws_backend`). The installer writes its 443/80 site
  template and keeps per-node mappings in the create-once drop-in
  `/etc/nginx/conf.d/chv-console-backends.conf`, while the standalone examples
  (`/usr/share/chv/examples/chv-example.conf` and
  `docs/examples/nginx/chv-ui.conf`) keep the map inline. The copies can still
  drift; contract tests pin the shared routing shape.
- The tier label for serving-from-packages moved to
  [CONTAINER-VERIFIED] on 2026-10-08: the container package-smoke leg
  (#549) enables `[webui]`, starts the binary behind the packaged
  proxy-only edge in a clean container built from the `.deb`s, and
  asserts the UI is served (`scripts/package/smoke-webui.sh`, wired
  into `package-pr.yml`). The same leg asserts the served CSP authorizes
  the inline bootstrap hash without `'unsafe-inline'` and renders the
  login page in Playwright through the TLS edge with no CSP violations
  (#1345).

---

## Hosting the Installer (`get.cellhv.com`)

> **Not currently stood up.** `get.cellhv.com` does not resolve (NXDOMAIN).
> This section is a future/optional hosting design, **not** a live install
> command. Use the raw-URL commands in
> [Quick Start](#quick-start-one-liner-install) above today.

If the endpoint were stood up, it would serve `scripts/install.sh` as plain
text so that operators could run
`curl -fsSL https://get.cellhv.com/ | sudo bash -s` (the script still needs
**bash**, not `sh`).

### Option A: GitHub Pages
1. Create a repo `o3kio/get.cellhv.com`
2. Add a `CNAME` file with `get.cellhv.com`
3. Serve `scripts/install.sh` as the index
4. Point DNS to GitHub Pages

### Option B: Cloudflare Worker
```javascript
export default {
  async fetch(request) {
    const installScript = await fetch('https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh');
    return new Response(installScript.body, {
      headers: { 'Content-Type': 'text/plain' }
    });
  }
};
```

### Recommended Release Workflow
1. Developer runs `./scripts/build-release.sh`
2. CI uploads `dist/chv-<VERSION>-linux-amd64.tar.gz` to GitHub Releases
3. The installer script at `get.cellhv.com` queries the GitHub API for the latest release tag
4. End user runs `curl -fsSL https://get.cellhv.com/ | sudo bash -s` (once the endpoint is stood up)

---

## Operations & Troubleshooting

The consolidated install/upgrade runbooks are
[Install troubleshooting](install/troubleshooting.md) and
[Upgrade CHV](install/upgrade.md); this section keeps the day-2 essentials.

### Restart Services
Restart the control plane first, the node daemons next, and the agent last.
The agent's startup replay must reach the current `chv-nwd`; see
[Upgrade CHV](install/upgrade.md#5-restart-in-order).

```bash
sudo systemctl restart chv-controlplane
sudo systemctl restart chv-stord chv-nwd
sudo systemctl restart chv-agent
sudo systemctl restart nginx
```

### View Logs
```bash
sudo journalctl -u chv-controlplane -f
sudo journalctl -u chv-agent -f
sudo journalctl -u chv-stord -f
sudo journalctl -u chv-nwd -f
```

### Post-deploy Web UI smoke test
```bash
CURL_CA_BUNDLE=/etc/chv/certs/ca.crt ./scripts/smoke-webui-auth.sh https://<host-or-ip>
```
For a multi-host `--role=control-plane` host, use
`CURL_CA_BUNDLE=/etc/chv/pki/cp-server-ca.crt` (or the issuer of an
operator-supplied edge certificate) instead.

### Agent Fails to Enroll
- Ensure `/etc/chv/bootstrap.token` exists and is readable by the `chv` user
- Verify the control plane is listening: `ss -tlnp | grep 8443`
- Check that the token was inserted into `bootstrap_tokens` and has not expired:
  ```bash
  sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
    "SELECT description, expires_at, used_at FROM bootstrap_tokens;"
  ```
- Review agent logs: `journalctl -u chv-agent -n 100`

### `chv-stord` or `chv-nwd` Keep Restarting
- Check daemon logs for missing binary paths or permission errors
- Verify the `chv-stord` and `chv-nwd` binaries are executable (`/usr/bin` for package installs, `/usr/local/bin` for the manual procedure)

### Database Issues
The database is SQLite at `/var/lib/chv/controlplane.db`. It is created automatically by `chv-controlplane` on first start via sqlx migrations.

```bash
# Inspect the database
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" .tables
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" "SELECT * FROM nodes;"

# Reset to clean state (destructive — removes all data)
sudo systemctl stop chv-controlplane chv-agent
sudo rm /var/lib/chv/controlplane.db
sudo systemctl start chv-controlplane
```

### Bridge / NAT Not Working
```bash
# Verify the default-network bridge is up (seeded default; chv-nwd owns it)
ip -o -4 addr show | grep '10.200.0.1/'   # exactly one interface must match
ip -o link show type bridge | grep -E 'br-|chvbr0'

# Upgraded from rc.6 or earlier? The legacy chvbr0 is still there and owns
# the same address. If the grep above prints two interfaces, remove it once:
#   sudo ip link del dev chvbr0
#   sudo rm -f /etc/network/interfaces.d/chvbr0 \
#              /etc/systemd/network/10-chvbr0.netdev \
#              /etc/systemd/network/11-chvbr0.network
#   # and any /etc/systemd/network/12-*.network containing Bridge=chvbr0
# A plain installer re-run refuses while persistent data exists; use --wipe
# only if the deployment is expendable. See docs/install/uninstall.md.

# Legacy bridge (only when INSTALL_CHV_NO_SEED=1)
ip addr show chvbr0

# Verify IP forwarding
sysctl net.ipv4.ip_forward

# Verify NAT rule
iptables -t nat -L POSTROUTING -n -v

# Verify interface is attached to bridge
bridge link show
```

### Web UI Shows JSON Parse Error
This happens when API endpoints return HTML instead of JSON.

**Fix:** Ensure nginx `proxy_pass` does not have a trailing slash:
```nginx
location /v1/ {
    proxy_pass http://127.0.0.1:8080;   # NO trailing slash after port
}
```

### Web UI Blank Page
- Verify `npm run build` succeeded, `index.html` exists in the configured UI
  directory (`/opt/chv/ui/` for manual installs, `/usr/share/chv/ui/` for
  packages), and `[webui] enabled = true` matches that `dir` in
  `/etc/chv/controlplane.toml`.
- Check the served `Content-Security-Policy` header and browser console. The
  binary includes the SHA-256 hashes of the shell's inline `<script>` blocks;
  if you replaced the UI tree on disk, restart `chv-controlplane` so it
  recomputes them. Do not add an nginx `root`/`try_files` or a hard-coded CSP
  hash override — the example nginx edge is proxy-only.
- If `:8080` serves the UI but the `:443` edge does not, fix the edge/TLS
  configuration (`sudo nginx -t && sudo systemctl restart nginx`) or use the
  binary `[http_tls]` path; nginx is not required for basic WebUI/API access.

### Permission Denied on `/dev/kvm`
- Ensure the `chv` user is in the `kvm` group: `groups chv`
- If just added: `sudo systemctl restart chv-agent`

### Cloud Hypervisor Fails to Open `/dev/net/tun`
The agent ships a closed device cgroup with explicit allowances. Both
`DeviceAllow=/dev/kvm rw` and `DeviceAllow=/dev/net/tun rw` are required in
`chv-agent.service`; a local unit drop-in that lists only `/dev/kvm` (or an
older unit) denies the NIC device, and `vm.boot` fails with
`Couldn't open /dev/net/tun: Operation not permitted` (rc.6 blocker B1).
`CapEff=0` and an ownerless nwd tap are expected; no `CAP_NET_ADMIN` is
needed. Compare the installed unit with `packaging/systemd/chv-agent.service`,
then `systemctl daemon-reload && systemctl restart chv-agent`.

If a VM was already started under the broken unit, delete and recreate it:
`start_vm` now fails visibly, and a retried start or stop/start cycle does not
restore a missing `config.net` (rc.6 blocker B6).

---

## Next Steps

- **Multi-node expansion (code-supported, unqualified):** The enrollment protocol is code-supported, but control-plane dispatch resolves a local Unix-socket path and cannot reach remote nodes. The qualified topology is single-host.
- **External storage:** Configure `chv-stord` backends for shared storage.
- **Networking:** Define tenant bridges and network segments via the Web UI or API.
- **TLS hardening:** Replace the self-signed CA/edge certificate with your organization's PKI (`INSTALL_CHV_TLS_CERT`/`INSTALL_CHV_TLS_KEY` or the paths in the nginx/`[http_tls]` config). Rotate `edge.key` root-only and never use `curl -k` for verification.
